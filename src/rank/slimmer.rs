//! The context slimmer.
//!
//! Given a question and a pile of extracted articles, choose the subset of
//! Markdown units that best fills a small model's context window.
//!
//! Ranking is by *section* — a heading and the text beneath it — because a
//! heading alone matches a question better than the paragraph that answers it
//! does. Scored unit by unit, headings took the budget and left their
//! paragraphs behind, which `benches/ranking.py` measures. What is emitted is
//! still units, so a section too large for the budget contributes its best
//! paragraphs.
//!
//! Selection is greedy MMR — maximal marginal relevance — over a combined score
//! of BM25 relevance, information density and document position, with a
//! redundancy penalty between sources. Redundancy matters more here than in classic retrieval:
//! web results overlap heavily, and three copies of the same paragraph from
//! three aggregators is the single most common way to waste a 4k window.

use std::collections::HashSet;

use rayon::prelude::*;

use crate::parse::{Article, Unit, UnitKind};
use crate::rank::bm25::Bm25;
use crate::rank::density::{density_from_tokens, is_stopword};
use crate::text;

/// Markdown level of the per-source header the slimmer writes.
const SOURCE_HEADING_LEVEL: usize = 2;

/// Tokens reserved for the blank line and any breadcrumb around a unit.
///
/// The budget has to cover what the slimmer itself writes — source headers,
/// URLs, breadcrumbs, elision markers — not just the units. Reserving here
/// keeps the estimate close; [`fit_to_budget`] then guarantees it.
const UNIT_OVERHEAD_TOKENS: usize = 4;

/// Where a section with no heading to end it is cut, in tokens.
const SECTION_TOKENS: usize = 256;

/// Tuning for [`slim`].
#[derive(Debug, Clone)]
pub struct SlimConfig {
    /// Hard budget for the produced context, in estimated LLM tokens.
    pub max_tokens: usize,
    /// Weight of BM25 relevance in the combined score.
    pub relevance_weight: f32,
    /// How much of relevance comes from supplied vectors rather than BM25,
    /// in `[0, 1]`. Ignored when no vectors are given.
    pub semantic_weight: f32,
    /// Weight of information density.
    pub density_weight: f32,
    /// Weight of the "earlier in the document" prior.
    pub position_weight: f32,
    /// How hard to penalise similarity to sections already selected from
    /// *other* sources, in `[0, 1]`. Sections of one page share a vocabulary
    /// because they share a subject, which is no reason to drop the second.
    pub diversity: f32,
    /// Sections scoring below this are never selected.
    pub min_score: f32,
    /// Information-density floor. A block below it is dropped even when the
    /// budget has room — an unfilled window beats a window full of filler.
    pub min_density: f32,
    /// Drop a unit that overlaps an already-selected one by more than this.
    pub dedupe_threshold: f32,
    /// Cap on tokens taken from any one source, so a single long page cannot
    /// crowd out corroborating sources.
    pub max_tokens_per_source: Option<usize>,
    /// Prefix each run of units with its heading breadcrumb.
    pub include_breadcrumbs: bool,
    /// Emit a `[…]` marker where units were skipped.
    pub mark_elisions: bool,
}

impl Default for SlimConfig {
    fn default() -> Self {
        SlimConfig {
            max_tokens: 2048,
            relevance_weight: 0.85,
            semantic_weight: 0.5,
            density_weight: 0.10,
            position_weight: 0.05,
            diversity: 0.35,
            min_score: 0.02,
            min_density: 0.10,
            dedupe_threshold: 0.80,
            max_tokens_per_source: None,
            include_breadcrumbs: true,
            mark_elisions: true,
        }
    }
}

impl SlimConfig {
    /// A config for a given context budget, leaving everything else default.
    pub fn with_budget(max_tokens: usize) -> Self {
        SlimConfig { max_tokens, ..Default::default() }
    }
}

/// One unit that made it into the context, with its scoring breakdown.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Selected {
    /// Index into the articles passed to [`slim`].
    pub source: usize,
    /// Index into that article's `units`.
    pub unit: usize,
    /// Combined score of the section this unit belongs to.
    pub score: f32,
    /// Normalised relevance of that section, in `[0, 1]`.
    pub relevance: f32,
    /// Information density in `[0, 1]`.
    pub density: f32,
    /// Estimated tokens contributed.
    pub tokens: usize,
}

/// A source that contributed at least one unit.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SourceRef {
    /// Index into the articles passed to [`slim`].
    pub index: usize,
    /// Page URL, if known.
    pub url: Option<String>,
    /// Page title, if known.
    pub title: Option<String>,
    /// Tokens taken from this source.
    pub tokens: usize,
}

/// The finished context.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Context {
    /// The query it was built for.
    pub query: String,
    /// Ready-to-prompt Markdown.
    pub markdown: String,
    /// Estimated tokens in [`Context::markdown`].
    pub tokens: usize,
    /// What was selected, in output order.
    pub selected: Vec<Selected>,
    /// Sources that contributed, in output order.
    pub sources: Vec<SourceRef>,
    /// Units that were available before selection.
    pub units_considered: usize,
}

struct Candidate<'a> {
    source: usize,
    unit_idx: usize,
    unit: &'a Unit,
    tokens: Vec<String>,
    /// The section's score, shared by every unit in it.
    base: f32,
    /// The section's relevance.
    relevance: f32,
    /// This unit's own relevance, which orders units within a section.
    own: f32,
    density: f32,
    boilerplate: u32,
}

impl Candidate<'_> {
    fn is_heading(&self) -> bool {
        self.unit.kind == UnitKind::Heading
    }
}

/// Build a context for `query` out of `articles`, under a token budget.
///
/// An empty query is legal and means "summarise": relevance drops out and the
/// selection is driven by density and position alone.
/// Embeddings supplied by the caller, for hybrid ranking.
///
/// BM25 cannot see that "딥러닝" and "deep learning" are the same subject, or
/// that a paragraph explains a term without naming it. An embedding model can,
/// and the caller already has one; what this crate can add is doing the
/// arithmetic across the rayon pool and folding it into the same selection.
///
/// `units` holds one vector per unit of every article, flattened in order --
/// exactly `[u for a in articles for u in a.units]`. Short units are filtered
/// out before scoring, so the alignment is against *all* units rather than the
/// ones that survive; indices are mapped internally.
pub struct Vectors<'a> {
    /// The query, embedded by the same model as the units.
    pub query: &'a [f32],
    /// One per unit, flattened over articles in order.
    pub units: &'a [Vec<f32>],
}

/// Rank and compress, using BM25 alone.
pub fn slim(query: &str, articles: &[Article], cfg: &SlimConfig) -> Context {
    slim_with_vectors(query, articles, cfg, None)
}

/// [`slim`], with caller-supplied embeddings blended into relevance.
///
/// Diversity still uses token overlap rather than vector distance. The
/// duplicate threshold is calibrated against overlap, and two paragraphs of
/// one article routinely sit above 0.8 cosine under a sentence transformer --
/// swapping the measure without recalibrating would silently start discarding
/// the second half of every source.
pub fn slim_with_vectors(
    query: &str,
    articles: &[Article],
    cfg: &SlimConfig,
    vectors: Option<Vectors<'_>>,
) -> Context {
    // "how much memory did it use" is a question about memory, but `it` and
    // `did` match nearly every section of prose. A query made of nothing else
    // is still a query, so it keeps them.
    let mut query_tokens = text::tokenize(query);
    if !query_tokens.iter().all(|t| is_stopword(t)) {
        query_tokens.retain(|t| !is_stopword(t));
    }

    // Flatten to a unit corpus. Headings are kept even when short because they
    // are what makes an excerpt navigable.
    let mut candidates: Vec<Candidate<'_>> = Vec::new();
    for (si, article) in articles.iter().enumerate() {
        for (ui, unit) in article.units.iter().enumerate() {
            let long_enough = unit.kind == UnitKind::Heading
                || text::visible_len(&unit.text) >= 24
                || unit.kind == UnitKind::Code;
            if long_enough && !unit.markdown.is_empty() {
                candidates.push(Candidate {
                    source: si,
                    unit_idx: ui,
                    unit,
                    tokens: Vec::new(),
                    base: 0.0,
                    relevance: 0.0,
                    own: 0.0,
                    density: 0.0,
                    boilerplate: 0,
                });
            }
        }
    }
    let units_considered = candidates.len();
    if candidates.is_empty() {
        return Context {
            query: query.to_string(),
            markdown: String::new(),
            tokens: 0,
            selected: Vec::new(),
            sources: Vec::new(),
            units_considered: 0,
        };
    }

    // Tokenisation and density are independent per unit and dominate the cost
    // of scoring, so they run across the rayon pool.
    let scored: Vec<(Vec<String>, f32, u32)> = candidates
        .par_iter()
        .map(|c| {
            let toks = text::tokenize(&c.unit.text);
            let d = density_from_tokens(&c.unit.text, &toks);
            (toks, d.score, d.boilerplate_hits)
        })
        .collect();
    for (c, (toks, d, bp)) in candidates.iter_mut().zip(scored) {
        c.tokens = toks;
        c.density = d;
        c.boilerplate = bp;
    }

    let sections = sections(&candidates);
    let titles: Vec<Vec<String>> =
        articles.iter().map(|a| text::tokenize(a.title().unwrap_or(""))).collect();
    let paths: Vec<Vec<String>> = sections
        .par_iter()
        .map(|s| text::tokenize(&candidates[s.start].unit.heading_path.join(" ")))
        .collect();

    // A section is indexed with its page title and enclosing headings: "the
    // options are" is only an answer about `VACUUM` because of what is above it.
    let section_tokens: Vec<Vec<&str>> = sections
        .iter()
        .zip(&paths)
        .map(|(s, path)| {
            let body = candidates[s.clone()].iter().flat_map(|c| &c.tokens);
            let title = &titles[candidates[s.start].source];
            title.iter().chain(path).chain(body).map(String::as_str).collect()
        })
        .collect();
    let unit_tokens: Vec<Vec<&str>> =
        candidates.iter().map(|c| c.tokens.iter().map(String::as_str).collect()).collect();
    let raw_relevance = Bm25::from_tokens(&section_tokens).score_all(&query_tokens);
    let raw_own = Bm25::from_tokens(&unit_tokens).score_all(&query_tokens);
    let max_rel = raw_relevance.iter().copied().fold(0.0f32, f32::max);
    let max_own = raw_own.iter().copied().fold(0.0f32, f32::max);
    let vocabulary: Vec<HashSet<String>> = sections
        .iter()
        .map(|s| candidates[s.clone()].iter().flat_map(|c| c.tokens.iter().cloned()).collect())
        .collect();

    // With no usable query signal, fold relevance's weight into density so the
    // budget still goes to the most informative blocks.
    let (w_rel, w_den) = if max_rel > 0.0 {
        (cfg.relevance_weight, cfg.density_weight)
    } else {
        (0.0, cfg.density_weight + cfg.relevance_weight)
    };

    let source_lengths: Vec<usize> = articles.iter().map(|a| a.units.len().max(1)).collect();

    // Where each article's units start in the caller's flat vector list.
    let mut offsets = Vec::with_capacity(articles.len());
    let mut seen = 0;
    for article in articles {
        offsets.push(seen);
        seen += article.units.len();
    }

    // Cosine against the query, per candidate, across the pool. Absent or
    // mismatched vectors simply contribute nothing rather than failing here --
    // the Python layer rejects a wrong-sized list up front, where the caller
    // can still act on it.
    let semantic: Vec<f32> = match &vectors {
        Some(v) if !v.query.is_empty() => candidates
            .par_iter()
            .map(|c| {
                let flat = offsets[c.source] + c.unit_idx;
                v.units.get(flat).map_or(0.0, |u| cosine(v.query, u).max(0.0))
            })
            .collect(),
        _ => vec![0.0; candidates.len()],
    };
    let w_sem = if vectors.is_some() { cfg.semantic_weight.clamp(0.0, 1.0) } else { 0.0 };

    let blend = |raw: f32, max: f32, sem: f32| {
        let lexical = if max > 0.0 { raw / max } else { 0.0 };
        (1.0 - w_sem) * lexical + w_sem * sem
    };
    for (s, raw) in sections.iter().zip(&raw_relevance) {
        // One matching paragraph makes a section relevant, so the best vector
        // speaks for it; averaging would punish the section for its length.
        let sem = semantic[s.clone()].iter().copied().fold(0.0f32, f32::max);
        let relevance = blend(*raw, max_rel, sem);

        let members = &mut candidates[s.clone()];
        let weight = |c: &Candidate<'_>| c.unit.tokens.max(1) as f32;
        let density = members.iter().map(|c| c.density * weight(c)).sum::<f32>()
            / members.iter().map(weight).sum::<f32>();
        // Journalism and documentation both front-load: a decaying prior on
        // document position is a weak signal, but a consistently correct one.
        let first = &members[0];
        let rel_pos = first.unit_idx as f32 / source_lengths[first.source] as f32;
        let position = 1.0 - rel_pos * 0.7;
        let base = w_rel * relevance + w_den * density + cfg.position_weight * position;
        for (i, c) in members.iter_mut().enumerate() {
            c.base = base;
            c.relevance = relevance;
            c.own = blend(raw_own[s.start + i], max_own, semantic[s.start + i]);
        }
    }

    // --- greedy MMR -------------------------------------------------------
    let mut chosen: Vec<usize> = Vec::new();
    let mut used_tokens = 0usize;
    let mut per_source = vec![0usize; articles.len()];
    let mut source_seen = vec![false; articles.len()];
    let source_overhead: Vec<usize> = articles
        .iter()
        .map(|a| {
            let title = a.title().unwrap_or("Untitled");
            let url = a.url.as_deref().unwrap_or("");
            text::estimate_tokens(&format!("## {title}\n<{url}>")) + 2
        })
        .collect();

    let mut open: Vec<usize> = (0..sections.len()).collect();
    // Highest similarity to anything taken from another source so far. Kept
    // running, since only the newest section can raise it.
    let mut similarity = vec![0.0f32; sections.len()];
    while let Some((slot, score)) = open
        .iter()
        .enumerate()
        .map(|(slot, &i)| {
            (slot, candidates[sections[i].start].base - cfg.diversity * similarity[i])
        })
        // `>=` on the reversed order keeps the earlier section on a tie.
        .rev()
        .max_by(|a, b| a.1.total_cmp(&b.1))
    {
        if score < cfg.min_score {
            break;
        }
        let picked = open.remove(slot);
        let source = candidates[sections[picked].start].source;

        // The heading first, then the paragraphs that match best, so a section
        // larger than what is left still contributes its answer.
        let mut order: Vec<usize> = sections[picked].clone().collect();
        order.sort_by(|&a, &b| {
            let (a, b) = (&candidates[a], &candidates[b]);
            b.is_heading().cmp(&a.is_heading()).then(b.own.total_cmp(&a.own))
        });
        let mut taken: Vec<usize> = Vec::new();
        let mut spent = if source_seen[source] { 0 } else { source_overhead[source] };
        let mut from_source = per_source[source];
        for i in order {
            let c = &candidates[i];
            // Two distinct legal/CTA phrases in one block is a precise enough
            // signal to reject outright rather than merely score down.
            if c.boilerplate >= 2 || (!c.is_heading() && c.density < cfg.min_density) {
                continue;
            }
            let cost = c.unit.tokens + UNIT_OVERHEAD_TOKENS;
            // Overlap is containment, so a heading "duplicates" any paragraph
            // that uses its words -- which is the paragraph worth having.
            // Headings are neither compared nor compared against.
            let repeats = |j: &usize| {
                let other = &candidates[*j];
                !c.is_heading()
                    && !other.is_heading()
                    && overlap(&c.tokens, &other.tokens) >= cfg.dedupe_threshold
            };
            if used_tokens + spent + cost > cfg.max_tokens
                || cfg.max_tokens_per_source.is_some_and(|cap| from_source + c.unit.tokens > cap)
                || chosen.iter().chain(&taken).any(repeats)
            {
                continue;
            }
            spent += cost;
            from_source += c.unit.tokens;
            taken.push(i);
        }
        // A heading with nothing under it answers nothing.
        if taken.iter().all(|&i| candidates[i].is_heading()) {
            continue;
        }

        used_tokens += spent;
        per_source[source] = from_source;
        source_seen[source] = true;
        chosen.extend(taken);
        for &i in &open {
            if candidates[sections[i].start].source != source {
                similarity[i] = similarity[i].max(set_overlap(&vocabulary[i], &vocabulary[picked]));
            }
        }
    }

    // --- render -----------------------------------------------------------
    // Selection reserved an estimate for the scaffolding; this makes the budget
    // a guarantee. Rendering is cheap next to fetching, so we render, measure
    // the real cost, drop the weakest unit and try again until it fits.
    chosen.sort_by_key(|&i| (candidates[i].source, candidates[i].unit_idx));
    let (markdown, selected, sources) = fit_to_budget(&mut chosen, &candidates, articles, cfg);

    let tokens = text::estimate_tokens(&markdown);
    Context { query: query.to_string(), markdown, tokens, selected, sources, units_considered }
}

/// Split candidates into runs that are ranked together.
///
/// A heading opens a section unless the one before it is still only headings,
/// so an `<h2>` followed directly by an `<h3>` stays with the text below both.
/// Prose with no headings is cut at [`SECTION_TOKENS`] between blocks.
fn sections(candidates: &[Candidate<'_>]) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let (mut start, mut tokens, mut has_body) = (0, 0, false);
    for (i, c) in candidates.iter().enumerate() {
        let new_source = i > 0 && candidates[i - 1].source != c.source;
        let full = tokens + c.unit.tokens > SECTION_TOKENS;
        if new_source || (has_body && (c.is_heading() || full)) {
            out.push(start..i);
            (start, tokens, has_body) = (i, 0, false);
        }
        tokens += c.unit.tokens;
        has_body |= !c.is_heading();
    }
    if start < candidates.len() {
        out.push(start..candidates.len());
    }
    out
}

/// Render, and if the result overruns the budget, drop the lowest-scoring unit
/// and render again.
fn fit_to_budget(
    chosen: &mut Vec<usize>,
    candidates: &[Candidate<'_>],
    articles: &[Article],
    cfg: &SlimConfig,
) -> (String, Vec<Selected>, Vec<SourceRef>) {
    loop {
        let rendered = render(chosen, candidates, articles, cfg);
        if chosen.is_empty() || text::estimate_tokens(&rendered.0) <= cfg.max_tokens {
            return rendered;
        }
        let weakest = chosen
            .iter()
            .enumerate()
            .min_by(|(_, a), (_, b)| {
                // Within the weakest section, a heading outlives its text.
                let (a, b) = (&candidates[**a], &candidates[**b]);
                a.base
                    .total_cmp(&b.base)
                    .then(a.is_heading().cmp(&b.is_heading()))
                    .then(a.own.total_cmp(&b.own))
            })
            .map(|(pos, _)| pos)
            .expect("chosen is non-empty");
        chosen.remove(weakest);
    }
}

/// Write the selected units as Markdown, with source headers and breadcrumbs.
fn render(
    chosen: &[usize],
    candidates: &[Candidate<'_>],
    articles: &[Article],
    cfg: &SlimConfig,
) -> (String, Vec<Selected>, Vec<SourceRef>) {
    let mut markdown = String::new();
    let mut selected = Vec::with_capacity(chosen.len());
    let mut sources: Vec<SourceRef> = Vec::new();
    let mut last_source: Option<usize> = None;
    let mut last_unit_idx: Option<usize> = None;
    let mut last_path: Vec<String> = Vec::new();

    // Rendered per source, so a source that contributes nothing visible can be
    // dropped whole. A citation with no text under it is pure overhead — and it
    // happens whenever the only unit selected from a page was its title, which
    // the source header already carries.
    let mut section = String::new();
    let mut section_selected: Vec<Selected> = Vec::new();
    let mut section_body = false;

    /// Commit the section just built, or discard it if it has no body.
    macro_rules! flush_section {
        () => {
            if section_body {
                if !markdown.is_empty() {
                    markdown.push_str("\n\n");
                }
                markdown.push_str(section.trim());
                selected.append(&mut section_selected);
            } else {
                sources.pop();
                section_selected.clear();
            }
            section.clear();
        };
    }

    for &i in chosen {
        let c = &candidates[i];
        let record = Selected {
            source: c.source,
            unit: c.unit_idx,
            score: c.base,
            relevance: c.relevance,
            density: c.density,
            tokens: c.unit.tokens,
        };

        if last_source != Some(c.source) {
            if last_source.is_some() {
                flush_section!();
                section_body = false;
            }
            let article = &articles[c.source];
            let title = article.title().unwrap_or("Untitled").to_string();
            let hashes = "#".repeat(SOURCE_HEADING_LEVEL);
            match &article.url {
                Some(url) => section.push_str(&format!("{hashes} {title}\n<{url}>")),
                None => section.push_str(&format!("{hashes} {title}")),
            }
            sources.push(SourceRef {
                index: c.source,
                url: article.url.clone(),
                title: article.title().map(str::to_string),
                tokens: 0,
            });
            last_source = Some(c.source);
            last_unit_idx = None;
            // The `## title` line above already establishes this level, so a
            // breadcrumb repeating it would be pure token waste.
            last_path = vec![title];
        }

        // Likewise for the document's own `<h1>`: it is the title we just wrote.
        let is_title_echo = c.unit.kind == UnitKind::Heading
            && c.unit.heading_path.is_empty()
            && Some(c.unit.text.as_str()) == articles[c.source].title();
        if is_title_echo {
            last_unit_idx = Some(c.unit_idx);
            if let Some(s) = sources.last_mut() {
                s.tokens += c.unit.tokens;
            }
            section_selected.push(record);
            continue;
        }

        if cfg.mark_elisions
            && let Some(prev) = last_unit_idx
            && c.unit_idx > prev + 1
        {
            section.push_str("\n\n[…]");
        }

        if cfg.include_breadcrumbs
            && c.unit.kind != UnitKind::Heading
            && !c.unit.heading_path.is_empty()
            && c.unit.heading_path != last_path
        {
            section.push_str(&format!("\n\n**{}**", c.unit.heading_path.join(" › ")));
            last_path = c.unit.heading_path.clone();
        }

        section.push_str("\n\n");
        section_body = true;
        if c.unit.kind == UnitKind::Heading {
            // The source header occupies `##`, so a document's own headings are
            // demoted to sit beneath it. Left alone, an article's `<h1>` would
            // render as a sibling of the source it came from.
            let level = (c.unit.level as usize + SOURCE_HEADING_LEVEL).min(6);
            section.push_str(&format!("{} {}", "#".repeat(level), c.unit.text));
            last_path = c.unit.heading_path.clone();
            last_path.push(c.unit.text.clone());
        } else {
            section.push_str(&c.unit.markdown);
        }
        last_unit_idx = Some(c.unit_idx);

        if let Some(s) = sources.last_mut() {
            s.tokens += c.unit.tokens;
        }
        section_selected.push(record);
    }
    if last_source.is_some() {
        flush_section!();
    }

    (markdown.trim().to_string(), selected, sources)
}

/// Cosine similarity, normalising as it goes so callers need not.
///
/// Returns 0 for a zero vector or a length mismatch, which is what "no signal"
/// should look like to the scorer.
fn cosine(a: &[f32], b: &[f32]) -> f32 {
    if a.len() != b.len() || a.is_empty() {
        return 0.0;
    }
    let (mut dot, mut na, mut nb) = (0.0f32, 0.0f32, 0.0f32);
    for (x, y) in a.iter().zip(b) {
        dot += x * y;
        na += x * x;
        nb += y * y;
    }
    if na == 0.0 || nb == 0.0 { 0.0 } else { dot / (na.sqrt() * nb.sqrt()) }
}

/// Overlap coefficient: `|A ∩ B| / min(|A|, |B|)`.
///
/// Chosen over Jaccard because a short paragraph fully contained in a longer
/// one scores 1.0 here and only ~0.4 under Jaccard — and containment is exactly
/// what syndicated copy looks like.
fn overlap(a: &[String], b: &[String]) -> f32 {
    set_overlap(&a.iter().map(String::as_str).collect(), &b.iter().map(String::as_str).collect())
}

fn set_overlap<T: Eq + std::hash::Hash>(a: &HashSet<T>, b: &HashSet<T>) -> f32 {
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if small.is_empty() {
        return 0.0;
    }
    small.iter().filter(|t| large.contains(t)).count() as f32 / small.len() as f32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::extract;

    fn article(url: &str, body: &str) -> Article {
        extract(body, Some(url)).unwrap()
    }

    const A: &str = r#"<article><h1>Tokio and rayon</h1>
      <p>Tokio drives the asynchronous I/O: thousands of in-flight requests on a handful of OS threads, with no per-request stack.</p>
      <p>Rayon then handles the CPU side, parsing every fetched document across a work-stealing pool of exactly as many threads as there are cores.</p>
      <p>Subscribe to our newsletter for more. All rights reserved. Privacy policy. Follow us on social media today.</p>
      </article>"#;

    const B: &str = r#"<article><h1>Cooking with paprika</h1>
      <p>Paprika is best bloomed in fat before the liquid goes in, which keeps the flavour from turning dusty and flat.</p>
      <p>Smoked varieties come from peppers dried over oak, and they will overwhelm a delicate stock if you are not careful.</p>
      </article>"#;

    #[test]
    fn on_topic_source_dominates_the_budget() {
        let arts = vec![article("https://a.dev/1", A), article("https://b.dev/2", B)];
        let ctx = slim("tokio rayon parallel parsing", &arts, &SlimConfig::with_budget(200));
        assert!(!ctx.markdown.is_empty());
        let from_a: usize = ctx.selected.iter().filter(|s| s.source == 0).map(|s| s.tokens).sum();
        let from_b: usize = ctx.selected.iter().filter(|s| s.source == 1).map(|s| s.tokens).sum();
        assert!(from_a > from_b, "a={from_a} b={from_b}\n{}", ctx.markdown);
    }

    #[test]
    fn respects_the_token_budget() {
        let arts = vec![article("https://a.dev/1", A), article("https://b.dev/2", B)];
        // The budget must cover the rendered output — source headers, URLs and
        // breadcrumbs included — not just the units that were selected.
        for budget in [20usize, 30, 50, 80, 150, 400] {
            let ctx = slim("tokio rayon", &arts, &SlimConfig::with_budget(budget));
            assert!(
                ctx.tokens <= budget,
                "budget {budget} overrun: rendered {} tokens\n{}",
                ctx.tokens,
                ctx.markdown
            );
        }
    }

    #[test]
    fn near_duplicate_sources_are_not_both_kept() {
        let arts = vec![article("https://a.dev/1", A), article("https://mirror.dev/1", A)];
        let ctx = slim("tokio rayon", &arts, &SlimConfig::with_budget(400));
        assert_eq!(ctx.sources.len(), 1, "mirror survived:\n{}", ctx.markdown);
    }

    #[test]
    fn boilerplate_paragraph_is_not_selected() {
        let arts = vec![article("https://a.dev/1", A)];
        let ctx = slim("tokio rayon", &arts, &SlimConfig::with_budget(400));
        assert!(
            !ctx.markdown.contains("All rights reserved"),
            "boilerplate selected:\n{}",
            ctx.markdown
        );
    }

    #[test]
    fn headings_are_demoted_below_the_source_header() {
        let arts = vec![article("https://a.dev/1", A)];
        let ctx = slim("tokio rayon parallel", &arts, &SlimConfig::with_budget(400));
        assert!(ctx.markdown.starts_with("## Tokio and rayon"));
        // The article's own `<h1>` must not become a sibling of the source header.
        for line in ctx.markdown.lines().skip(1) {
            assert!(
                !line.starts_with("# ") && !line.starts_with("## "),
                "heading collided with the source header: {line:?}\n{}",
                ctx.markdown
            );
        }
    }

    #[test]
    fn a_source_contributing_only_its_title_is_dropped() {
        // Two near-identical pages with different titles: the second has
        // nothing to add but its heading, and a citation with no body under it
        // is wasted budget.
        let arts = vec![
            article("https://a.dev/1", A),
            article("https://mirror.dev/1", &A.replace("Tokio and rayon", "Tokio plus rayon")),
        ];
        let ctx = slim("tokio rayon", &arts, &SlimConfig::with_budget(400));
        for (i, line) in ctx.markdown.lines().enumerate() {
            if line.starts_with("## ") {
                let rest: String = ctx.markdown.lines().skip(i + 1).collect::<Vec<_>>().join("");
                let rest = rest.replace(['<', '>'], "");
                assert!(
                    rest.trim().len() > 40,
                    "dangling source header with no body:\n{}",
                    ctx.markdown
                );
            }
        }
    }

    #[test]
    fn a_heading_brings_the_paragraph_under_it() {
        // The answer shares no word with the question except through its
        // heading, and denser, unrelated prose competes for the same budget.
        let page = r#"<article><h1>Database manual</h1>
          <h2>Release history</h2>
          <p>Version 9.6 shipped in 2016, 10.0 in 2017, 11.0 in 2018, 12.0 in 2019 and 13.0 in 2020, each with 180 fixes.</p>
          <h2>Vacuum settings</h2>
          <p>Dead rows are reclaimed by a background worker, which wakes up whenever enough of them have piled up in a table.</p>
          <h2>Benchmarks</h2>
          <p>Throughput reached 41,000 transactions per second on 32 cores with 128 GB of memory and 4 NVMe drives.</p>
          </article>"#;
        let arts = vec![article("https://db.dev/1", page)];
        let ctx = slim("vacuum settings", &arts, &SlimConfig::with_budget(70));
        assert!(ctx.markdown.contains("Dead rows"), "{}", ctx.markdown);
    }

    #[test]
    fn a_paragraph_is_not_a_duplicate_of_its_heading() {
        // Every word of the heading is in the paragraph, which containment
        // reads as a perfect duplicate -- and is what a good answer looks like.
        let page = r#"<article><h1>Guide</h1><h2>Event loop</h2>
          <p>The event loop runs one task at a time and switches whenever a task awaits something that is not ready.</p>
          </article>"#;
        let arts = vec![article("https://a.dev/1", page)];
        let ctx = slim("event loop", &arts, &SlimConfig::with_budget(200));
        assert!(ctx.markdown.contains("one task at a time"), "{}", ctx.markdown);
    }

    #[test]
    fn output_cites_its_sources() {
        let arts = vec![article("https://a.dev/1", A)];
        let ctx = slim("tokio", &arts, &SlimConfig::with_budget(400));
        assert!(ctx.markdown.contains("<https://a.dev/1>"));
        assert!(ctx.markdown.contains("## Tokio and rayon"));
        assert_eq!(ctx.sources[0].url.as_deref(), Some("https://a.dev/1"));
    }

    #[test]
    fn empty_query_falls_back_to_density() {
        let arts = vec![article("https://a.dev/1", A)];
        let ctx = slim("", &arts, &SlimConfig::with_budget(200));
        assert!(!ctx.selected.is_empty());
        assert!(ctx.selected.iter().all(|s| s.relevance == 0.0));
    }

    #[test]
    fn no_articles_yields_empty_context() {
        let ctx = slim("anything", &[], &SlimConfig::default());
        assert_eq!(ctx.tokens, 0);
        assert_eq!(ctx.units_considered, 0);
    }

    #[test]
    fn cosine_handles_the_degenerate_cases() {
        assert_eq!(cosine(&[1.0, 0.0], &[1.0, 0.0]), 1.0);
        assert!((cosine(&[1.0, 0.0], &[0.0, 1.0])).abs() < 1e-6);
        assert_eq!(cosine(&[0.0, 0.0], &[1.0, 1.0]), 0.0, "zero vector is no signal");
        assert_eq!(cosine(&[1.0], &[1.0, 1.0]), 0.0, "length mismatch is no signal");
        // Callers should not have to normalise.
        assert!((cosine(&[3.0, 0.0], &[9.0, 0.0]) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn vectors_can_lift_a_unit_bm25_cannot_see() {
        // The query shares no word with the paragraph that answers it, which
        // is the case BM25 cannot rank and an embedding model can.
        let doc = extract(
            "<html><body><article>\
             <p>Deep learning, deep learning, deep learning is named here often.</p>\
             <p>다층 신경망을 여러 겹 쌓아 표현을 학습하는 방법입니다. 충분히 긴 문장입니다.</p>\
             </article></body></html>",
            None,
        )
        .unwrap();
        let articles = [doc];
        let cfg = SlimConfig { max_tokens: 40, ..Default::default() };

        // One vector per unit, in order: the second unit is the match.
        let units: Vec<Vec<f32>> = articles[0]
            .units
            .iter()
            .enumerate()
            .map(|(i, _)| if i == 1 { vec![1.0, 0.0] } else { vec![0.0, 1.0] })
            .collect();
        let query = [1.0f32, 0.0];

        let plain = slim("deep learning", &articles, &cfg);
        assert_eq!(
            plain.selected.first().map(|s| s.unit),
            Some(0),
            "BM25 picks the paragraph that repeats the query words"
        );
        let hybrid = slim_with_vectors(
            "deep learning",
            &articles,
            &SlimConfig { semantic_weight: 1.0, ..cfg.clone() },
            Some(Vectors { query: &query, units: &units }),
        );
        let picked = |c: &Context| c.selected.first().map(|s| s.unit);
        assert_ne!(picked(&plain), picked(&hybrid), "vectors changed what was chosen");
        assert_eq!(picked(&hybrid), Some(1), "the semantic match wins");
    }

    #[test]
    fn a_zero_semantic_weight_is_the_lexical_ranking() {
        let doc = extract(
            "<html><body><article><p>Tokio drives asynchronous io on many cores here.</p>\
             <p>Paprika is a spice, and this sentence is long enough to count.</p>\
             </article></body></html>",
            None,
        )
        .unwrap();
        let articles = [doc];
        let units = vec![vec![0.0f32, 1.0]; articles[0].units.len()];
        let cfg = SlimConfig { semantic_weight: 0.0, ..Default::default() };
        let a = slim("tokio", &articles, &cfg);
        let b = slim_with_vectors(
            "tokio",
            &articles,
            &cfg,
            Some(Vectors { query: &[1.0, 0.0], units: &units }),
        );
        assert_eq!(a.markdown, b.markdown);
    }

    #[test]
    fn overlap_detects_containment() {
        let a = text::tokenize("tokio drives the asynchronous io");
        let b = text::tokenize("tokio drives the asynchronous io on a handful of threads");
        assert!(overlap(&a, &b) > 0.95);
        assert!(overlap(&a, &text::tokenize("paprika and oak")) < 0.2);
    }
}
