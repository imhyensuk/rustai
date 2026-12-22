//! The end-to-end pipeline: a question in, a context window out.
//!
//! Each stage is usable on its own — [`Pipeline::search`], [`Pipeline::read`],
//! [`crate::parse::extract`], [`crate::rank::slim`] — but [`Pipeline::research`]
//! is the reason the crate exists. It runs the network stages on tokio and the
//! CPU stages on rayon, which is the split that keeps the memory ceiling flat:
//! no stage ever holds more than the documents currently in flight.

use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use rayon::prelude::*;

use crate::error::{Error, Result};
use crate::http::{FetchConfig, Fetcher, Page};
use crate::parse::{Article, ExtractOptions, extract_with};
use crate::rank::{Context, SlimConfig, slim};
use crate::search::{Provider, Router, SearchConfig, SearchOutcome, SearchResult};
use crate::sources;

/// How long a source may take before a lower-ranked one is started beside it.
///
/// A page usually answers within 0.7s and one in ten takes over two, so a
/// second separates the slow from the ordinary without doubling every run.
const SPARE_AFTER: Duration = Duration::from_secs(1);

/// The longest wait for a site's turn before trying another source instead.
const QUEUE_AT_MOST: Duration = Duration::from_secs(2);

/// Why a source gave nothing.
enum Miss {
    /// Its site is owed a pause first.
    Queued,
    /// The stage it was lost at, and the reason.
    Failed(&'static str, String),
}

/// A configured pipeline: fetcher, providers, extractor and slimmer.
#[derive(Debug, Clone)]
pub struct Pipeline {
    router: Router,
    extract: ExtractOptions,
    slim: SlimConfig,
}

/// Everything one research run produced.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Research {
    /// The query as asked.
    pub query: String,
    /// The context to hand to a model.
    pub context: Context,
    /// Search hits, best first, including ones that failed to fetch.
    pub results: Vec<SearchResult>,
    /// Successfully extracted articles, best-ranked first.
    pub articles: Vec<Article>,
    /// `(stage, message)` for anything that went wrong without stopping the run.
    pub failures: Vec<(String, String)>,
}

impl Pipeline {
    /// Build a pipeline with default settings everywhere.
    pub fn new() -> Result<Self> {
        Self::builder().build()
    }

    /// Start configuring a pipeline.
    pub fn builder() -> PipelineBuilder {
        PipelineBuilder::default()
    }

    /// The underlying fetcher, for reusing its connection pool.
    pub fn fetcher(&self) -> &Fetcher {
        self.router.fetcher()
    }

    /// This pipeline searching other providers, over the same connections.
    ///
    /// The two share one [`Fetcher`], so they also share its pacing: a host is
    /// owed the same pause whichever of them asks.
    pub fn with_providers(&self, providers: Vec<Provider>) -> Pipeline {
        let cfg = SearchConfig { providers, ..self.router.config().clone() };
        Pipeline { router: Router::new(self.fetcher().clone(), cfg), ..self.clone() }
    }

    /// Run a search across the configured providers.
    pub async fn search(&self, query: &str) -> SearchOutcome {
        self.router.search(query).await
    }

    /// Fetch URLs concurrently. Order matches the input.
    pub async fn fetch(&self, urls: &[String]) -> Vec<Result<Page>> {
        self.fetcher().fetch_many(urls).await
    }

    /// Fetch and extract, dropping nothing: failures come back in place.
    ///
    /// Stack Exchange questions, arXiv papers and articles in Europe PMC are
    /// read through those sites' own APIs, which give the answers and the full
    /// text where the page gives a refusal or an abstract. [`Pipeline::fetch`]
    /// always returns the page itself.
    pub async fn read(&self, urls: &[String]) -> Vec<Result<Article>> {
        // Collected first: mapping the stream itself borrows in a way that keeps
        // the whole future from being `Send`, and so from being spawned.
        let reads: Vec<_> = urls.iter().map(|url| sources::read(self.fetcher(), url)).collect();
        let pages: Vec<Result<Page>> = futures_util::stream::iter(reads)
            .buffered(self.fetcher().config().concurrency)
            .collect()
            .await;
        // Fetching was I/O-bound and is done; extraction is pure CPU, so it
        // moves to rayon rather than blocking a tokio worker.
        pages
            .into_par_iter()
            .map(|page| {
                let page = page?;
                extract_with(&page.body, Some(&page.final_url), &self.extract)
            })
            .collect()
    }

    /// Read down a ranked list until `want` pages have yielded something.
    async fn collect(&self, urls: &[&str], want: usize) -> (Vec<Article>, Vec<(String, String)>) {
        let patience = self.router.patience();
        // A page whose site wants fifteen seconds between requests loses its
        // place to the next result, and is only waited for if those run out.
        let prompt = match patience {
            Some(_) => self.fetcher().unless_queued(QUEUE_AT_MOST),
            None => self.fetcher().clone(),
        };
        let start = |rank: usize, fetcher: &Fetcher| {
            let (url, fetcher) = (urls[rank].to_string(), fetcher.clone());
            async move { (rank, self.read_one(&fetcher, &url).await) }
        };
        let mut candidates = 0..urls.len().min(want.saturating_mul(2));
        let mut waiting: Vec<usize> = candidates.by_ref().take(want).collect();
        let mut pending: FuturesUnordered<_> =
            waiting.iter().map(|&rank| start(rank, &prompt)).collect();
        let mut queued: Vec<usize> = Vec::new();
        let mut done: Vec<(usize, Article)> = Vec::new();
        let mut failures = Vec::new();

        let spare_timer = tokio::time::sleep(SPARE_AFTER);
        tokio::pin!(spare_timer);
        let mut spares_started = false;

        // Fewer will do as time goes on: half once patience runs out, and any
        // at all after three times as long.
        let started = tokio::time::Instant::now();
        let patience_timer = tokio::time::sleep(patience.unwrap_or_default());
        tokio::pin!(patience_timer);
        let mut enough = want;
        while done.len() < enough {
            let more = tokio::select! {
                next = pending.next() => {
                    let Some((rank, result)) = next else { break };
                    waiting.retain(|w| *w != rank);
                    match result {
                        Ok(article) => {
                            done.push((rank, article));
                            0
                        }
                        Err(Miss::Queued) => {
                            queued.push(rank);
                            1
                        }
                        Err(Miss::Failed(stage, why)) => {
                            failures.push((format!("{stage}:{}", urls[rank]), why));
                            1
                        }
                    }
                }
                () = &mut spare_timer, if !spares_started => {
                    spares_started = true;
                    pending.len()
                }
                () = &mut patience_timer, if patience.is_some() && enough > 1 => {
                    let half = want.div_ceil(2);
                    enough = if enough > half { half } else { 1 };
                    patience_timer.as_mut().reset(started + patience.unwrap_or_default() * 3);
                    0
                }
            };
            for rank in candidates.by_ref().take(more) {
                waiting.push(rank);
                pending.push(start(rank, &prompt));
            }
            if candidates.is_empty() && done.len() + pending.len() < want {
                queued.sort_unstable();
                for rank in queued.drain(..) {
                    waiting.push(rank);
                    pending.push(start(rank, self.fetcher()));
                }
            }
        }
        for (ranks, why) in [
            (waiting, "dropped: still waiting when enough sources had answered"),
            (queued, "dropped: its site asks for time between requests"),
        ] {
            failures.extend(ranks.iter().map(|r| (format!("fetch:{}", urls[*r]), why.to_string())));
        }
        // Whichever answered first, the best-ranked source still leads.
        done.sort_by_key(|(rank, _)| *rank);
        (done.into_iter().map(|(_, article)| article).collect(), failures)
    }

    /// Fetch and extract one page, or say which stage it was lost at.
    async fn read_one(&self, fetcher: &Fetcher, url: &str) -> std::result::Result<Article, Miss> {
        let page = sources::read(fetcher, url).await.map_err(|e| match e {
            Error::Queued { .. } => Miss::Queued,
            e => Miss::Failed("fetch", e.to_string()),
        })?;
        let opts = self.extract.clone();
        // Extraction is pure CPU, and the other downloads share this task.
        let extracted = tokio::task::spawn_blocking(move || {
            extract_with(&page.body, Some(&page.final_url), &opts)
        });
        let article = match extracted.await {
            Ok(result) => result,
            Err(e) => Err(Error::Parse(e.to_string())),
        }
        .map_err(|e| Miss::Failed("extract", e.to_string()))?;
        // A page that yielded nothing usable is a failure, not an empty
        // source: keeping it would only dilute the ranking.
        if article.units.is_empty() {
            return Err(Miss::Failed("extract", "no content extracted".into()));
        }
        Ok(article)
    }

    /// Search, read the top results, and compress them into a context window.
    ///
    /// `max_sources` is how many usable pages to collect. One that fails is
    /// replaced by the next result, and one that is slow has a spare started
    /// beside it, so up to twice that many pages may be requested. Half of
    /// them will do once [`SearchConfig::patience`] runs out, and one after three
    /// times that. Whatever is still in flight then is dropped and listed in [`Research::failures`].
    pub async fn research(&self, query: &str, max_sources: usize) -> Research {
        let outcome = self.search(query).await;
        let mut failures: Vec<(String, String)> =
            outcome.failures.iter().map(|(p, m)| (format!("search:{p}"), m.clone())).collect();

        let urls: Vec<&str> = outcome.results.iter().map(|r| r.url.as_str()).collect();
        let (articles, missed) = self.collect(&urls, max_sources).await;
        failures.extend(missed);

        let context = slim(query, &articles, &self.slim);
        Research { query: query.to_string(), context, results: outcome.results, articles, failures }
    }
}

/// Builder for [`Pipeline`].
#[derive(Debug, Clone, Default)]
pub struct PipelineBuilder {
    fetch: FetchConfig,
    search: SearchConfig,
    extract: ExtractOptions,
    slim: SlimConfig,
}

impl PipelineBuilder {
    /// Replace the fetch configuration.
    pub fn fetch(mut self, cfg: FetchConfig) -> Self {
        self.fetch = cfg;
        self
    }

    /// Replace the search configuration.
    pub fn search(mut self, cfg: SearchConfig) -> Self {
        self.search = cfg;
        self
    }

    /// Replace the extraction configuration.
    pub fn extract(mut self, cfg: ExtractOptions) -> Self {
        self.extract = cfg;
        self
    }

    /// Replace the slimming configuration.
    pub fn slim(mut self, cfg: SlimConfig) -> Self {
        self.slim = cfg;
        self
    }

    /// Build the pipeline.
    pub fn build(self) -> Result<Pipeline> {
        let fetcher = Fetcher::with_config(self.fetch)?;
        Ok(Pipeline {
            router: Router::new(fetcher, self.search),
            extract: self.extract,
            slim: self.slim,
        })
    }
}

impl Default for ExtractOptions {
    fn default() -> Self {
        ExtractOptions::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builder_wires_every_stage() {
        let pipeline = Pipeline::builder()
            .fetch(FetchConfig { concurrency: 4, ..Default::default() })
            .search(SearchConfig {
                providers: vec![Provider::Wikipedia("ko".into())],
                limit: 3,
                per_provider: 5,
                ..Default::default()
            })
            .slim(SlimConfig::with_budget(512))
            .build()
            .unwrap();
        assert_eq!(pipeline.fetcher().config().concurrency, 4);
        assert_eq!(pipeline.slim.max_tokens, 512);
    }

    #[test]
    fn changing_providers_keeps_the_fetcher() {
        let base = Pipeline::new().unwrap();
        let other = base.with_providers(vec![Provider::Arxiv]);
        assert!(base.fetcher().shares_state_with(other.fetcher()));
        assert_eq!(other.router.config().providers, vec![Provider::Arxiv]);
        assert_eq!(base.router.config().providers.len(), 2);
    }

    /// Compiling is the test: a server runs these on whichever thread is free.
    #[test]
    fn a_pipeline_can_be_used_from_a_spawned_task() {
        fn spawnable(_: impl Future + Send) {}
        let pipeline = Pipeline::new().unwrap();
        spawnable(pipeline.read(&[]));
        spawnable(pipeline.research("x", 1));
    }

    #[test]
    fn default_pipeline_builds() {
        assert!(Pipeline::new().is_ok());
    }

    #[test]
    fn invalid_fetch_config_fails_the_build() {
        let err =
            Pipeline::builder().fetch(FetchConfig { concurrency: 0, ..Default::default() }).build();
        assert!(err.is_err());
    }
}
