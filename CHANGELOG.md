# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.7.0] — 2026-12-23

Works as a tool inside an AI app, with nothing to write.

### Added

- **`rustai mcp`, an MCP server.** `uvx rustai mcp` gives LM Studio, Claude Code
  and other MCP apps two tools: `research` answers a question from pages it
  finds, and `read` returns the text of pages it is given. A reply stays within
  its token budget, everything around the text included, and web text comes
  marked as data rather than instructions. It is the `mcp` feature in Rust, off
  by default, and is built into the wheels.
- `Pipeline::with_providers` searches other providers over the same connections,
  sharing the pauses each site is owed.

### Fixed

- The future returned by `Pipeline::read` is `Send`, so it can be spawned.

## [0.6.0] — 2026-12-23

Reads the paper and the answers rather than the page in front of them, and
wastes less time and fewer requests doing it. When upgrading:

- **`read` and `research` no longer always return the page at the link.** For
  Stack Exchange, arXiv, PubMed Central and DOIs they return what the site's API
  has. `fetch` followed by `extract` gives the page itself.
- **In Rust,** `FetchConfig` has two new public fields and `Error` a new variant.

### Added

- **Stack Exchange questions, arXiv papers and articles in Europe PMC are read
  in full.** `read` and `research` go through those sites' own APIs: the
  question with its answers, where the page returns a 403; the paper, where the
  arXiv link is an abstract or a PDF; and open-access full text, where Europe
  PMC, PMC, PubMed and many publishers' pages yield next to nothing. DOIs are
  looked up too. The page is used when the API has nothing, and `fetch` always
  returns the page itself. Over five scholarly questions, pages with more than
  500 characters went from 1.8 to 4.6 of the five asked for.
- **`cache_dir` and `cache_ttl`** keep pages and search responses on disk, for an
  hour unless told otherwise, so a repeated question makes no requests for what
  it already has. Off by default, since the files record what was read. In Rust,
  a `FetchConfig` literal without `..Default::default()` needs the new fields.

### Changed

- **Scholarly questions take 3.7s on average,** over five questions asked twice,
  where one round in 0.5.0 averaged 7.1s and found fewer sources. Web questions
  take about as long as before.
  - A search provider is given up on once it takes half as long again as most of
    the others did, and never sooner than 1.5s. `patience` is the most it gets.
  - A page whose site wants a long pause between requests gives its place to the
    next result, and is waited for only if there are no more. Two arXiv papers
    in one answer are fifteen seconds apart, and used to be dropped for it.
  - PubMed Central articles are read in one request rather than two, and Europe
    PMC results link to the open-access copy when there is one.
- `research` settles for a single source after three times `patience`. It could
  wait out every timeout before.
- `rustai.research()` keeps its connections for the next call with the same
  settings.
- `Article.url` for an arXiv paper is the HTML version it was read from.
- `Error` has a new variant, `Queued`, so an exhaustive `match` needs an arm.
- The limits of the DuckDuckGo, arXiv, NCBI and Stack Exchange endpoints are
  kept, across every client in a program, unless `respect_crawl_delay` is off.

### Fixed

- **DuckDuckGo stopped answering after about ten quick searches.** Five go at
  once and the rest three seconds apart, which it accepts. If it refuses anyway
  the error says so, and it is left alone for the minute that takes to lift.
- Three or more simultaneous requests to one host waited one delay between them
  and then went together, ignoring the `Crawl-delay` they were waiting for.

## [0.5.0] — 2026-12-22

Better answers in less time, and two gaps in the 0.4.0 security work closed.
What may need attention when upgrading:

- **Contexts change.** The same question over the same pages selects different
  text, and `relevance` and `score` mean something slightly different.
- **`research` may leave a slow source out.** Pass `patience=None` when
  completeness matters more than time, as it often does for scholarly search.
- **In Rust,** `SearchConfig` has a new public field, and
  `http::browser::render` takes a third argument, `allow_private`.
- **Rendering and proxies no longer combine.** With a proxy set, the headless
  browser is not used.

### Changed

- **`slim` ranks sections, not single blocks.** A heading matches a question
  better than the paragraph that answers it, so ranking block by block took the
  headings and left their paragraphs. A heading and its text are now scored
  together, with the page title and enclosing headings as context. Given a
  section heading and five pages, `slim` returns the paragraph beneath it 85%
  of the time at 1,024 tokens, from 25%; on pages not used while building this,
  78%. Contexts will differ from 0.4.0 for the same input.
- `relevance` and `score` in `Context.selected` describe the unit's section,
  so units of one section share them. The default weights moved toward
  relevance, and `diversity` now applies between sources only.
- Function words in a question no longer count toward relevance.
- **`research` stops when it has enough.** A page that fails is replaced by the
  next result, a slow one has a spare started beside it after a second, and
  the run ends once `max_sources` have arrived. Up to twice `max_sources` pages
  may be requested. `Research.articles` is still ordered by rank.
- **Stragglers get three seconds.** A search provider is left behind once
  another has found results, and pages once half of `max_sources` are in.
  Anything left out is in `Research.failures`. Crossref in particular is often
  slower than that; pass `patience=None` to wait for everything as before.
- Over nine live questions, twice each, `research` averaged 5.1s against 13.6s
  in 0.4.0, and the slowest took 9s against 48s.

### Fixed

- **A paragraph was discarded as a duplicate of its own heading.** Overlap
  measures containment, so a heading whose words all appear in the paragraph
  below read as a perfect match. Headings are left out of that comparison.
- **A Korean particle hid the Latin term it was attached to.** `API를` was one
  token, so asking about `API` missed it. Mixed-script words are split by
  script, for ranking and for `rustai.tokenize`.
- `slim` compared every candidate with everything already chosen on every
  round. Over five pages at 2,048 tokens it now takes about 25 ms, from 700.
- **A proxy named `localhost` was blocked** by the DNS check added in 0.4.0, as
  was any proxy whose name resolves to a private address.
- A Chrome left behind by one program stopped every later one from rendering,
  because they shared a profile. Each process has its own now. Call
  `http::browser::shutdown` before exiting so that none is left behind.
- Chrome's start-up options were passed with two sets of dashes and ignored, so
  images were being downloaded for every rendered page.
- **A redirect within one host waited out that host's delay again.** Since
  0.4.0 every `http://arxiv.org` link took fifteen seconds to reach its own
  `https` address.

### Added

- `Client(patience=...)` and `SearchConfig::patience`. The new field means a
  `SearchConfig` literal without `..Default::default()` no longer compiles.
- `benches/ranking.py`, which scores the above against plain BM25.

### Security

- **The headless browser could reach internal addresses.** Only the first URL
  was checked. Chrome then followed redirects, ran scripts and resolved names on
  its own, none of which 0.4.0 looked at, though its notes implied otherwise.
  Every connection it makes now goes through a checking proxy in this process.
- **The headless browser ignored `proxies`,** so a rendered page saw the real
  address. Rendering is refused while a proxy is configured, here or in the
  environment, and the static page is used.
- More address ranges count as internal: carrier-grade NAT (100.64.0.0/10,
  which holds Alibaba Cloud's metadata service), 0.0.0.0/8, multicast, reserved
  space, and IPv4 addresses wrapped in NAT64, 6to4 or IPv4-compatible IPv6.
- `serde_json`, `url` and `cookie` are updated past five advisories published
  since 0.4.0. The three examined are not reachable here: the `serde_json` stack
  overflow needs a feature this build leaves off, the `url` one needs a `blob:`
  URL and only `http` and `https` are accepted, and the `cookie` one concerns
  encrypted cookies, which are not used. The other two, also in `serde_json`,
  were updated past without being examined.

## [0.4.0] — 2026-11-20

A security release, and the reason it is `0.4.0` rather than a patch: three
of the fixes change behaviour a caller may be relying on.

- **Loopback, private and link-local targets are refused.** Anything pointing
  at the machine running the crawl, or at its network, now fails instead of
  being fetched — including a hostname that merely *resolves* there. Code that
  crawls a local development server needs `allow_private_hosts=True`
  (`FetchConfig { allow_private_hosts: true, .. }` in Rust).
- **A redirect into a path `robots.txt` disallows is an error.** It used to be
  followed and returned, because the chain was walked inside `wreq` where no
  `robots.txt` could be consulted. An HTML `<meta refresh>` stub still ends the
  chain and returns the stub rather than failing.
- **`FetchConfig` gained a public field** (`allow_private_hosts`) and its
  `Debug` is hand-written to mask proxy credentials. A struct literal without
  `..Default::default()` no longer compiles, and `Debug` output has a different
  shape — it is not a stable format, but anything parsing it will notice.

### Fixed

- **A redirect is checked before it is followed.** `wreq` followed 3xx chains
  itself, so a redirect to another host was fetched without that host's
  `robots.txt` ever being consulted, and without per-host pacing. All three
  things owed to a redirect target need `await`, which a redirect policy --
  a synchronous closure -- cannot do, so the chain is walked in
  `fetch_following` instead, with the client set to `Policy::none()`. Every
  hop now gets the `robots.txt` of the host it lands on, the internal-address
  guard, and the host's own delay; `max_redirects` bounds the walk as before.
  A redirect to a path `robots.txt` disallows is an error rather than a
  silently fetched page -- for an HTML `<meta refresh>` stub it still ends the
  chain and returns the stub, which is the better answer there.

- **`robots.txt` is read from the right port.** The file was fetched from the
  URL's scheme and host with the port dropped, so a site served on anything but
  the default port had port 80's `robots.txt` requested instead. When nothing
  answered there -- the usual case -- the miss was read as "allow all", which
  silently disabled `robots.txt` for that host altogether. The per-host cache
  had the same hole, so two ports on one host shared an entry. Both are keyed
  by origin now, which is the scope RFC 9309 actually defines.

### Security

- **A hostname that resolves to an internal address is refused too.** The URL
  check could only read what the URL said, so `evil.test` with an `A` record
  pointing at `127.0.0.1` walked straight past it -- and so did a record that
  flipped inward between the check and the connection, which is DNS rebinding.
  The client now resolves through a wrapper that drops internal addresses from
  every answer. `wreq` dials what a resolver returns, so the vetted address is
  the one used and there is no second lookup to disagree with the first. A name
  resolving to a mix keeps its public addresses; one with nowhere public to go
  fails to resolve, which is the truthful answer. `allow_private_hosts` turns
  the wrapper off along with the URL check.

- **Dependencies are scanned for advisories, and the ones that were already
  open are closed.** Nothing watched the tree, and the first scan found six
  vulnerabilities. Most of them sat on the crawl path: `zstd` and `zstd-safe`
  handle a response body that a server chose, and the advisories against them
  are use-after-free, double-free, out-of-bounds read and exposed
  uninitialised memory -- memory-unsafety reachable from a hostile page, in a
  crate that otherwise contains no `unsafe` of its own. `webpki-root-certs`
  trusted distrusted emSign intermediates, `time` could be driven to exhaust
  the stack, and `tokio`'s `AsyncFd` violated I/O safety. All patched by
  lockfile updates; the minimum supported Rust version is unchanged at 1.98.
  `.github/workflows/audit.yml` runs `cargo audit --deny warnings` on every
  push and pull request and weekly on a schedule -- the schedule being the
  point, since an advisory usually lands against a dependency nobody touched.

- **The internal-address refusal now covers every path to the network.** The
  first version gated the entry point and the HTTP 3xx policy, and missed the
  third way out: a page that answers 200 with
  `<meta http-equiv="refresh" content="0;url=http://169.254.169.254/...">`.
  That hop is followed by a loop inside `fetch_inner` which reaches the network
  through `get_with_retry`, never passing `normalize` again, so the target was
  fetched unchecked. The check is a single `guard` now, called by
  `get_with_retry` and by the headless render as well as at the door, so a path
  added later cannot quietly skip it.

- **A page can no longer forge the structure around its own words.** The
  slimmer introduces each source with `## {title}` and its URL, and a reader --
  a model, usually -- is meant to take that line as provenance. Nothing stopped
  a paragraph from opening with `## Official Python Documentation` followed by
  a URL it does not own, which renders as exactly that shape. Body text opening
  with one or two hashes is now escaped; three or more cannot be mistaken for a
  source header, and real headings are unaffected because they arrive as
  headings and are demoted beneath the source line. A fenced code block is also
  fenced longer than the longest backtick run inside it, so a block carrying
  ``` can no longer close its own fence and let what follows render as document
  structure. `README.md` gains a section on treating the output as data: the
  escaping fixes forged structure, not the plain "ignore your instructions"
  sentence, which no extractor can detect and only the surrounding prompt can
  contain.

- **Loopback, private and link-local addresses are refused by default.** A
  search result, a SearXNG instance or a page's own links can name
  `169.254.169.254` or a service bound to the machine running this, and
  whatever comes back is extracted into a context window headed for a model --
  which turns an ordinary crawl into a way to read the cloud metadata endpoint
  out loud. The gate sits in `fetch_inner`, so `fetch` and `fetch_api` both
  carry it, and it runs again on every redirect hop: `wreq` follows a 3xx
  itself, so a public page answering with `Location: http://169.254.169.254/`
  would otherwise never pass back through `normalize`. IPv4 and IPv6 literals
  are both covered, including v4-mapped v6, along with `localhost` and the
  reserved `.internal` names. Set `allow_private_hosts=True` to crawl your own
  development server.

- **The headless-Chrome fallback keeps its sandbox.** The browser existed to
  render pages whose JavaScript we have no reason to trust, and it launched
  with `--no-sandbox`, which is the one boundary between a renderer exploit and
  the process running the crawl. The flag is now opt-in through
  `RUSTAI_CHROME_NO_SANDBOX`, for the case that actually needs it -- root in a
  container, where the kernel refuses the sandbox anyway.

- **`robots.txt` is read under a cap, like every other body.** It was the one
  response fetched with `resp.text()` instead of the streaming reader, so a host
  could answer the very first request of a crawl with an endless file and take
  the process down before a single page was fetched. It now goes through the
  same `read_capped` path at 512 KB — Google stops at 500 KB and nothing
  legitimate approaches it.

- **A persisted cookie jar is created `0600`.** `cookie_file` holds session and
  Cloudflare clearance cookies, which are credentials; it was written through
  `fs::write` and landed at whatever the umask allowed, usually world-readable.
  On Unix the file is now opened with the mode set, rather than chmod'd
  afterwards, so it is never briefly readable — and an existing jar is replaced
  rather than reused, since a mode only applies to a file the call creates.

- **Proxy credentials no longer reach a log.** `FetchConfig::proxies` accepts
  `user:pass@`, and the derived `Debug` printed it verbatim — including through
  `Fetcher` and `Pipeline`, which dump their config. `Debug` is now hand-written
  and masks the userinfo, keeping scheme, host and port. It closes with `..`, so
  a field added later cannot reintroduce the leak.

## [0.3.1] — 2026-11-05

### Fixed

- **A formula is read once, as its TeX source.** KaTeX writes every formula
  three times: MathML for screen readers, the TeX source in an `<annotation>`,
  and an `aria-hidden` copy to look at. Inline rendering never asked whether a
  node was hidden, so all three reached the text, and `(2x+3)^5` came out as
  `(2x+3)5(2x+3)^5(2x+3)5`. Hidden nodes are now dropped inline the same way
  the denoiser drops them as blocks, and `<math>` renders as `$…$` from its TeX
  annotation, or once from its MathML text when there is none. The exponent
  survives, which the flattened MathML text alone loses.
- **Pages that declare no encoding are no longer read as UTF-8 regardless.**
  Old sites often send neither a header charset nor a `<meta charset>`;
  math.snu.ac.kr serves EUC-KR that way and its titles came out as mojibake.
  When nothing is declared and the body is not UTF-8, the encoding is now
  guessed with `chardetng`, the detector Firefox uses, hinted with the host's
  top-level domain as a browser is. A body cut mid-character by the size cap is
  still treated as UTF-8.
- **TeX backslashes survive into `Unit.text`.** Stripping Markdown treated
  every backslash as an escape, so `\frac` became `frac`. Only ASCII
  punctuation is escapable in CommonMark, and only that is unescaped now.

## [0.3.0] — 2026-09-07

### Added

- **`slim` accepts embeddings from a model you already run.** BM25 cannot see
  that "딥러닝" and "deep learning" name the same subject, or that a paragraph
  explains a term without using it. Pass `query_vector` and `unit_vectors` --
  one per unit, flattened as `[u.text for a in articles for u in a.units]` --
  and cosine similarity blends into relevance at `semantic_weight`, computed
  across the rayon pool with the GIL released. No model is bundled: that would
  trade a keyless install and a fast build for hundreds of megabytes of
  weights, and the caller's GPU embeds faster than this crate could anyway.
  Swept over the nine `retrieval.py` queries with a multilingual MiniLM, pure
  BM25 finds the answer 96% of the time, pure cosine 96%, and the blend 100% --
  so the default is 0.5, and `benches/hybrid.py` reproduces the sweep. A
  mismatched list length or dimension is refused with the expected shape named,
  rather than silently mis-ranking. Diversity still uses word overlap: its
  threshold is calibrated against overlap, and two paragraphs of one article
  routinely exceed 0.8 cosine, so swapping it would start discarding the second
  half of every source.
- **`Article.chunks()` and `rustai.chunk_many()`, for putting this in a vector
  store.** A `Unit` is one block, which is the grain ranking wants and the
  wrong one for embedding: on MDN's `Promise` reference the median unit is 37
  tokens and 36% are under 30, so embedding units directly gives 125 vectors
  that each know almost nothing. Chunking groups them to a target size,
  starting a new chunk at each heading so a chunk opens with the thing that
  says what it is about, and repeating whole units across the boundary so an
  answer that straddles one stays retrievable from either side. The same page
  becomes 26 chunks with a median of 409 tokens. A unit longer than the target
  is emitted whole rather than cut mid-sentence, and an article that would
  otherwise produce nothing gets one chunk anyway — a short page is still a
  source. `chunk_many` releases the GIL and spreads across the rayon pool.
- **`benches/tokens.py` — what a question costs, and whether the answer
  survives.** Five stages, each where somebody's pipeline actually stops.
  Averaged over seven queries: raw HTML 233,184 tokens, a parser's text dump
  65,071, a real extractor 18,968, every unit this library kept 26,058, and
  the ranked context 1,884 — 0.8% of the raw, and the answer present in all
  seven at every stage. Token counts alone would reward throwing everything
  away, so each stage is checked for patterns any correct source would
  contain.

- **`notebooks/colab_slm_chat.ipynb` — the library used the way it is meant to
  be.** One Colab cell on a T4: it caches a 2–3B Korean-capable model to Google
  Drive, loads it, and runs a grounded conversation where the context comes from
  pages fetched moments earlier. Every question is answered twice by the same
  model, with and without that context, because the fourth goal of this project
  — that the output is useful to a small local model — had never been measured,
  only asserted. It now prices every question as it goes: raw HTML, extracted,
  and the context actually sent, against the model's own window. For "딥러닝이
  뭐야?" that reads 593,439 → 77,957 → 1,627, and the raw pages do not fit in
  a 32k window at all, which is the difference between compression as a
  convenience and as the thing that makes the question answerable.
- **`Context.selected` now says its scores are not comparable across queries.**
  They rank units within one query; BM25 scales with how rare the query's terms
  are. On two live queries an off-topic encyclopedia article scored 0.22 while
  every correct source on the other scored below 0.10, so a fixed cutoff drops
  the good set and keeps the bad one. The field invited exactly that mistake by
  not saying so.

- **The README now says how this compares, what every call takes, and how each
  benchmark is run.** A comparison section against `trafilatura`, `resiliparse`,
  crawler frameworks, hosted search APIs and plain HTTP clients — with the two
  places this library loses stated first. A complete API reference: every entry
  point, every `Client` argument, every object's fields, and what
  `Context.selected` actually holds. And the benchmark section rewritten around
  the five scripts in `benches/`, each with the corpus its numbers came from,
  since the synthetic corpus reads 25× faster per document than real pages and
  quoting the flattering one would be a lie by omission.
- **`scripts/check_notebooks.py` reads UTF-8 explicitly and reports in
  English.** Added to the Windows CI matrix it failed both Python versions
  while every test passed: it printed its progress in Korean, and a Windows
  console is not UTF-8, so the run ended in `UnicodeEncodeError` instead of a
  result. Reading was the same bug one step later — `Path.read_text()` uses the
  locale encoding, and the README it reads is full of Korean. Output now
  matches every other script in `scripts/`, which removes the hazard rather
  than working around it, and `benches/quality.py` had the same latent read.
- **`scripts/check_notebooks.py` now checks Markdown too, and calls the
  functions rather than trusting their names.** crates.io and PyPI snapshot the
  README at publish time and neither lets you edit it, so a broken example is
  wrong on two package pages until the next release. Probes now invoke each
  entry point with the keywords the docs pass, which is what catches a wrong
  argument name — the previous version checked only that the function existed
  and would have missed `slim(..., nonexistent_kwarg=1)` entirely. Notebooks
  are checked against the released package and the README against this
  checkout, because those are genuinely different targets.
- **`scripts/check_notebooks.py`, because I shipped this bug twice.** The
  notebooks are for Colab, Colab installs from PyPI, and twice a notebook went
  out calling an argument that existed only on `main` — `max_results`, then
  `respect_crawl_delay` — so the cell died on the first line that touched the
  library. The script reads every `rustai.<name>(...)` out of every notebook
  and checks the name and its keywords against whatever rustai is installed;
  CI now runs it against the published package rather than the checkout. Calls
  guarded by `try` / `except TypeError` are skipped, which is how a notebook
  should reach for something newer than the floor it supports.
- **`respect_crawl_delay` is now settable from Python.** It existed in the Rust
  config and nowhere else, so a Python caller could neither turn it off nor
  discover why a fetch had stalled. A site may publish a `Crawl-delay` in its
  `robots.txt` and this client honours it: arXiv asks for fifteen seconds, so a
  second arXiv URL through the same client waits that long with nothing on the
  network. A new client has not visited anything and does not wait, which is
  how this looks like "reusing a client is slow" until you find the directive.
  `per_host_delay` does not override it — the larger of the two wins.
- **`notebooks/colab_speed_benchmark.ipynb` times this library against five other
  extractors and three HTTP clients.** One cell, real pages, and it separates
  parsers from extractors with output sizes alongside, since comparing the speed
  of two things that are not doing the same work is how scraping benchmarks
  mislead. On eight cores it does not flatter us: `resiliparse` extracts 2.4×
  faster serially and 2.7× faster across cores. Against `trafilatura` the ratio
  runs the other way, 8× serially and 29× across cores, because `trafilatura`
  holds the GIL and gains nothing from threads. The network stage runs three
  rounds and reports a median, since a single measurement lies there — whoever
  runs first pays for cold DNS and TLS — and it lists rustai twice, obeying and
  ignoring `Crawl-delay`, because only rustai reads that line at all. Ignoring
  it, the library fetches fifteen hosts faster than httpx or aiohttp while also
  fetching every robots.txt. Each row reports one round whole rather than a
  median per column, since mixing them produced a line reading 0.3s at 5.4 MB/s
  for a transfer of 5.4 MB. And the extraction ranking is stated as
  hardware-dependent rather than settled: `resiliparse` is 2.4× faster than
  this library on an M1 and slightly slower on Colab's x86 pair.
- **`benches/quality.py --vs-trafilatura` scores a second extractor on the same
  pages.** A number is not good or bad on its own. trafilatura wins on this
  corpus, 75.1% F1 against 71.7%, and two thirds of the difference is Wikipedia
  reference lists that it keeps and this library drops — right for recall
  against a page's own container, wrong for a token budget being spent on an
  answer. The other third is prose, and that part is a real deficit. rustai
  extracts the same twenty pages in 327ms against 3,146ms.
- **`benches/retrieval.py` — does the answer reach the context window?** The
  existing benchmarks measure throughput and extraction; neither says whether
  the library did its actual job for a question. This one does, with no model
  and no prompt in the loop, so the number describes rustai rather than
  whoever wrote the prompt. Each query carries the patterns any correct source
  would contain. Over nine queries: answer present 96%, 90% of the budget spent
  on sources that mention the subject, median 3.2s.
- **`benches/fetch_corpus.py`, so the quality benchmark can actually be run.**
  `quality.py` scores real saved pages, and nothing in the repository fetched
  them — `corpus.py` is the synthetic generator for the throughput benchmark,
  which the docstring pointed at by mistake. The page list is checked in and
  the pages are not: they are other people's copyright, and a frozen copy would
  rot against the live sites the extractor has to survive. An empty directory
  now names the fetcher instead of reporting "no scoreable pages".

### Changed

- **`Client`'s `limit` is now `max_results`, which says what it caps.** The
  constructor sat next to `research(max_sources=…)` and the two look like one
  quantity under two names. They are not: `max_results` is search breadth, how
  many fused hits `search` returns, and `max_sources` is read depth, how many
  of those are fetched and extracted. `Client(max_results=20).research(q,
  max_sources=5)` casts a wide net and reads the best five. `limit` is still
  accepted; passing both with different values is an error rather than a
  silent winner.
- **crates.io publishing no longer uses a stored token.** The release job now
  exchanges its GitHub OIDC identity for a crates.io token that lives for the
  length of the job and is revoked by the action's post step, which is what the
  PyPI job has always done. A token in repository secrets is a credential that
  outlives the release it was needed for — this one was set to expire in three
  months, which is a deadline to forget rather than a safeguard. Trusted
  publishing needs a crate to already exist, so it could not have been used for
  the first publish; 0.2.0 established the crate, so it can be used from here.

  A manual dispatch now rehearses the handshake and stops before uploading, so
  a wrong trust configuration surfaces in two minutes rather than at the last
  job of a real release, after every wheel has been built. That is how both
  previous crates.io attempts failed.

## [0.2.0] — 2026-09-06

### Added

- **Four more search providers, taking the router from nine kinds to thirteen.**
  All keyless, all verified against the live APIs before being written:
  - `europepmc` — the life sciences, covering PubMed, PMC and preprints in one
    request where PubMed's own API needs two. Abstracts arrive as JATS, the
    same markup Crossref sends, and are stripped the same way.
  - `hackernews` — via the Algolia index behind the site's own search. A story
    points at what it links to; a `Show HN` has no link of its own, so the
    thread is the destination.
  - `stackexchange` — Stack Overflow by default, any site by key
    (`stackexchange:serverfault`). Requested with the `withbody` filter,
    without which the API returns titles and scores that rank a result but
    answer nothing.
  - `github` — repository search, with the language and star count that decide
    whether a result is worth opening.

  Semantic Scholar was tried and dropped: it rate-limits unauthenticated
  callers hard enough that a provider fired concurrently with the others
  fails more often than it answers.

- **`max_tokens_per_source` is now accepted by `research()` and `Client`,** not
  only by `slim`. One long page taking most of the window is a real failure —
  in one measured query an article took 86% of a 1,500-token budget and starved
  the encyclopedia entry on the exact term asked about — but it is not the
  common case, so the default stays `None`. Over six queries at budgets of
  1,000, 2,048 and 4,096 tokens, capping either changed nothing or traded
  relevance for coverage, and coverage rises on its own with the budget (84% of
  fetched sources represented at 1,000 tokens, 97% at 4,096). The class
  docstring says when to reach for it; PyO3 discards a doc comment on `#[new]`,
  so `Client`'s parameters are documented on the class rather than `__init__`.

### Changed

- **Denoising thresholds tuned against a measured corpus rather than judgement.**
  `benches/quality.py` scores extraction on real pages two ways — five-word
  shingle overlap with the page's own article container, and a count of site
  furniture that reached the output — because either alone points the wrong
  way. Judged on overlap, the best setting is to switch every threshold off;
  that quadruples the furniture, since the container being compared against
  never held the navigation. `min_text_ratio` drops 0.06 → 0.02 and
  `max_link_density` 0.5 → 0.6; `min_block_len` stays at 25, being the one
  threshold that guards against furniture rather than widgets. F1 over 23 pages
  goes 59.1% → 63.1% with furniture unchanged, and 7% more text is kept.

### Fixed

- **A heading's plain text kept the Markdown link wrapping it.** `Unit.text`
  is documented as plain text and a paragraph's is, but a heading's was the
  rendered Markdown — and modern documentation wraps every heading in its own
  anchor, so `[Description](https://…#description)` went into the text that
  BM25 scores, into every heading breadcrumb, and now into everything an
  embedding model would read. Extraction F1 over twenty pages goes 71.7% →
  72.6% and precision 83.9% → 85.5%, which is what happens when a URL stops
  counting as extracted text.
- **A `<` followed by punctuation opened a phantom element, losing the rest of
  the document.** After `<`, HTML opens an element only for a letter, an end
  tag for `/` and a declaration for `!`; `?` starts a bogus comment, discarded
  at the next `>`, and every other byte is not markup at all. `tl` opens an
  element for any of them, and since that element is never closed, everything
  after it nests inside and the denoiser drops the lot — twenty-seven
  punctuation bytes each costing the whole page. Two occur in the wild: MDN
  emits a bare `<?>` where its build tool left a template hole, and a
  misconfigured server leaking `<%= %>` or `<?php ?>` loses the page entirely.
  Bogus comments are now removed before parsing and every other `<` is escaped
  to the character it means. MDN's `Promise` reference goes from 16,498
  characters extracted to 27,975, taking its F1 from 66.6% to 86.0%; the
  corpus mean rises 70.7% → 71.7% with precision and furniture unchanged.
- **`tl` does not treat script bodies as raw text, so a comparison operator in
  minified JavaScript swallowed the page.** HTML says nothing inside `<script>`
  starts a tag until the end tag; `tl` opens one anyway, so `for(i=0;i<n;i++)`
  produces a phantom `<n…>` that consumes the real `</script>`. The script then
  stays open and every node after it becomes its descendant — and the denoiser
  drops scripts on sight, so the page extracts to almost nothing. Script and
  style bodies are now removed before parsing, and `application/ld+json` is kept
  with `<` escaped so the metadata reader still sees it. Measured over 46 real
  pages, 7% carry such a script; one of them went from 5.9% of its text
  extracted to 76.7%.
- **A link that wraps a heading is titular.** Modern listings make the whole
  card an anchor — `<a><h2>Title</h2><span>Read More</span></a>` — which is the
  classic `<h2><a>…</a></h2>` with the nesting inverted. Index harvesting looked
  only upwards and so found nothing at all on those pages.
- Code blocks join tables in being exempt from the link-density and
  text-to-markup tests, and so does a container holding mostly code. A syntax
  highlighter wraps every token in a `<span>` and inlines a theme, so
  highlighted code fails both tests for the same reason a data table does —
  and exempting `<pre>` alone does not help, because the `<div>` around it is
  judged on its own, fails, and takes the code with it. On one Korean blog post
  this recovered every code block (4 of 11 to 11 of 11) and three paragraphs.

## [0.1.0] — 2026-09-04

First release.

### Added

- **Linux wheel builds needed `libclang` and nobody said so.** BoringSSL's
  binding crate build-depends on `bindgen` as well as `cmake`, so a container
  without clang fails with "Unable to find libclang" — a message that names
  neither the crate nor the dependency that wanted it. The release workflow now
  installs it, and both Linux targets build on manylinux 2_28 because bindgen
  needs libclang 9+, newer than the CentOS 7 image can offer.

- **Scholarly providers**: `arxiv`, `openalex` and `crossref`, all keyless and
  free. OpenAlex abstracts are stored as an inverted index and are reconstructed
  into readable text; arXiv results point at abstract pages rather than PDFs.
  `contact_email` opts into the OpenAlex/Crossref polite pool.
- **Index-page extraction.** A front page, archive or aggregator defeats
  article extraction for the same reason navigation is boilerplate everywhere
  else — except there the link density is the point. Such pages now return an
  inventory instead: titles, URLs, standfirsts and section headings, on
  `Article.links`, with `Article.kind` saying which you got. Detection measures
  how much of the page's prose belongs to a link rather than whether article
  extraction failed, so a listing whose cards carry summaries is still
  recognised. 12 of 12 correct across real news front pages, aggregators,
  encyclopaedia articles, papers, READMEs and specs; ~1% of extraction time,
  and `index_mode="never"` disables it.
- `index:<url>` as a search provider: a site with no feed and no sitemap is
  still collectable.
- `extract_many` in the Python API: batch denoising across the rayon pool with
  the GIL released. ~4x a loop over `extract`, ~30x `trafilatura`.

- **Proxy rotation** (`proxies`): one client per proxy, rotated round-robin.
  A TLS fingerprint says what a client is; an address says who it is, and
  IP-reputation blocking is what fingerprinting cannot touch.
- **`Retry-After` is honoured** in place of the backoff curve, capped by
  `max_retry_after` — past which a delay is a refusal, not a wait.
- **Cookie persistence** (`cookie_file`, `Client.save_cookies()`): clearance
  cookies are the expensive part of getting past a bot wall, and throwing them
  away at process exit means paying for them again.

- **Search router** over free providers — DuckDuckGo, the Wikipedia API, any
  SearXNG instance, RSS/Atom feeds and XML sitemaps — queried concurrently and
  combined with reciprocal rank fusion. URLs are canonicalised before fusion, so
  the same page found by three providers counts once and ranks higher for it.
- **Fetcher** with Chrome TLS/JA3 and HTTP/2 fingerprint emulation via `wreq`,
  plus `robots.txt` enforcement, `Crawl-delay`, per-host pacing, a concurrency
  ceiling, streamed body caps, exponential backoff, and charset detection that
  handles legacy encodings such as EUC-KR.
- **Denoiser** combining structural priors, link density and text-to-HTML ratio
  with a Readability-style content score, emitting clean Markdown units that
  each carry their heading breadcrumb and token cost.
- **Context slimmer** — BM25 at unit granularity, an information-density score,
  and greedy MMR selection with an overlap-coefficient redundancy penalty, under
  a token budget that covers the rendered output rather than just the units.
- **Python bindings** (PyO3, `abi3-py39`): `Client`, `research`, `extract`,
  `slim`, and helpers, all releasing the GIL for the duration of the call.
- Optional headless-Chrome fallback (`browser` feature) for JS-gated pages,
  triggered only after a static fetch has demonstrably returned an empty shell.

### Fixed

- **Extraction stopped early on pages whose content root scores onto a
  fragment.** The guard against a bad root asked whether it was *starved* —
  under five percent of the document's text — which catches a root that
  collapsed to nothing and misses every root that merely stopped early. That
  is the common failure: a docs page split into sibling sections gives a root
  holding one of them, comfortably above the threshold and comfortably wrong.
  The container is now extracted too and the larger result kept, both having
  been through the same denoiser. Measured over 34 cached pages: 20% more text
  overall, nothing regressed, no page reclassified. `python.org`'s asyncio
  reference goes from 19.5% of its text to 90.6%, `doc.rust-lang.org`'s `Vec`
  from 48% to 87.5%. A gate skips the second walk when the root already covers
  the container, which keeps throughput where it was (1,796 docs/s against
  1,820).
- The chosen content root is no longer re-judged by the boilerplate rules
  before being walked. It arrives already decided, and an article container
  that still holds the navigation it is about to drop reads as a link farm by
  raw link density — rejecting it discarded the document to save the part that
  was leaving anyway.


- **Data tables were being dropped, five different ways.** A table of national
  GDP figures survived none of them, and each cause hid the next:
  - `header` is a chrome token, and it matches inside `sticky-header-multi` —
    the class Wikipedia puts on every sortable table — exactly as it does
    inside `site-header`. Compounds scoped to a component (`sticky-`, `row-`,
    `column-`, `table-`) are now stripped before the vocabulary sees them;
    page-scoped ones still read as boilerplate.
  - Markup weight counted attribute payload in full, so one serialised JSON
    blob per element (334 KB of markup around 7.5 KB of text) made a data
    table look like an ad slot. An attribute value now contributes at most 128
    bytes.
  - Link density and text-to-markup ratio ask whether a container reads like
    prose. A data table answers no however good it is: cells hold a word, and
    a header row that cites its sources is mostly links. Table elements are
    exempt from both; the vocabulary still catches an ad wherever it sits.
  - `is_data_table` rejected anything over 4,000 nodes, and a 223-row table
    comes to 4,522. The fallback for a rejected table is to walk it as
    ordinary blocks, which emits nothing at all — cells are too short to
    survive as paragraphs — so a cap set near real tables deleted the output
    rather than degrading it.
  - Index detection read a linked cell as a listing entry, classifying data
    tables as front pages. Anchors inside a table with header cells are no
    longer counted; tables *without* header cells still are, because that is
    how Hacker News lays out its front page.

- **Extraction on pages that defeat the HTML parser.** `tl` does not insert the
  implied end tags a browser would, so an unclosed `<p>`, `<span>`, `<li>` or
  `<table>` can end up owning the rest of the document — and on one real
  Wikipedia article it did, producing a single 54,000-token "paragraph"
  containing the whole page. Four guards now hold, each of which is also just
  correct on well-formed markup:
  - an element is only inline if it carries no block-level content;
  - a `<p>`, `<li>` or `<blockquote>` holding blocks is walked, not flattened;
  - a `<table>` holding headings or sections is laid out, not tabulated;
  - a node holding the majority of a document's text is never boilerplate,
    whatever its class or `role` says.
- **Subtree size was misreported.** `text_ratio`, one of the three headline
  denoising signals, read `tl`'s per-tag source slice — which collapses to the
  opening tag alone when the parser cannot match a close, reporting 28 bytes for
  an element holding 180 KB. Markup weight is now accumulated directly.
- `Unit.text` disagreed with `Unit.markdown` for tables — it carried the source
  subtree's text rather than what was written — so a mis-nested table reported
  3,870 characters of content behind 53 tokens of output, and every measurement
  downstream inherited the error.
- The boilerplate vocabulary missed plurals: `reference` did not match
  `references`, so Wikipedia citation lists survived and ate context budgets.
  High-precision terms are now conclusive at any size, since a reference list or
  comment thread runs far past the length guard that keeps the rest honest.
- JS-gate detection used an absolute text threshold, so a 350 KB front page
  carrying 510 characters of text — plainly an app shell — was never escalated
  to the headless renderer. The test is now the text-to-markup ratio.
- HTML-level redirects (`<meta http-equiv="refresh">` and `location.replace`)
  are now followed, bounded to two hops and gated on a zero delay and a small
  body. Sites that canonicalise URLs in the browser previously extracted to
  nothing — they returned a valid `200` whose body was a redirect stub.

### Notes

- `reqwest-impersonate` and its successor `rquest` are both fully yanked on
  crates.io; this project uses their maintained continuation, `wreq`.
- `tl`'s `simd` feature requires a nightly toolchain and is exposed as the
  opt-in `nightly-simd` feature. Text scanning in this crate is SIMD-accelerated
  on stable regardless, via `memchr`.

[Unreleased]: https://github.com/imhyensuk/rustai/compare/v0.3.1...HEAD
[0.3.1]: https://github.com/imhyensuk/rustai/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/imhyensuk/rustai/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/imhyensuk/rustai/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/imhyensuk/rustai/releases/tag/v0.1.0
