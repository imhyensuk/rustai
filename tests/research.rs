//! `research` against a server in this process: what happens when a source
//! fails, or is slow, or a whole provider is.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustai_core::http::FetchConfig;
use rustai_core::pipeline::{Pipeline, Research};
use rustai_core::search::{Provider, SearchConfig};

/// Far longer than anything here should wait.
const SLOW: Duration = Duration::from_secs(4);

/// Longer than it takes to start and fetch a spare.
const PATIENCE: Option<Duration> = Some(Duration::from_millis(1800));

/// Serves `/feed/a,b,c` as an RSS feed linking to `/a`, `/b` and `/c`. Names
/// are one word each, since a feed ranks by the words in its links. A path
/// containing `slow` answers after [`SLOW`], and one containing `gone` is a 404.
struct Server {
    base: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let seen = Arc::new(Mutex::new(Vec::new()));
        let (root, log) = (base.clone(), Arc::clone(&seen));
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let (root, log) = (root.clone(), Arc::clone(&log));
                std::thread::spawn(move || {
                    let mut line = String::new();
                    let mut reader = BufReader::new(stream.try_clone().expect("clone"));
                    let _ = reader.read_line(&mut line);
                    let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                    log.lock().expect("lock").push(path.clone());

                    let feed = path.strip_prefix("/feed/");
                    if path.contains("slow") && feed.is_none_or(|f| f.starts_with("slow-feed")) {
                        std::thread::sleep(SLOW);
                    }
                    let (status, kind, body) = match feed {
                        Some(names) => (200, "application/rss+xml", rss(&root, names)),
                        None if path.contains("gone") => (404, "text/plain", "no".into()),
                        None => (200, "text/html", page(&path)),
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\n\
                         Connection: close\r\n\r\n{body}",
                        body.len()
                    );
                });
            }
        });
        Server { base, seen }
    }

    fn pages_requested(&self) -> usize {
        self.seen.lock().expect("lock").iter().filter(|p| !p.starts_with("/feed/")).count()
    }

    async fn research(
        &self,
        feeds: &[&str],
        max_sources: usize,
        patience: Option<Duration>,
    ) -> (Research, Duration) {
        let pipeline = Pipeline::builder()
            .fetch(FetchConfig {
                allow_private_hosts: true,
                respect_robots: false,
                per_host_delay: Duration::ZERO,
                retries: 0,
                ..Default::default()
            })
            .search(SearchConfig {
                providers: feeds
                    .iter()
                    .map(|f| Provider::Rss(format!("{}/feed/{f}", self.base)))
                    .collect(),
                patience,
                ..Default::default()
            })
            .build()
            .expect("pipeline");
        let start = Instant::now();
        let result = pipeline.research("tokio", max_sources).await;
        (result, start.elapsed())
    }
}

fn rss(root: &str, names: &str) -> String {
    let items: String = names
        .split(',')
        .map(|n| {
            // A page called `localhost` is linked to by that name.
            let root = if n == "localhost" { root.replace("127.0.0.1", n) } else { root.into() };
            format!("<item><title>tokio</title><link>{root}/{n}</link></item>")
        })
        .collect();
    format!("<?xml version=\"1.0\"?><rss version=\"2.0\"><channel>{items}</channel></rss>")
}

fn page(path: &str) -> String {
    format!(
        "<title>{path}</title><article><h1>{path}</h1><p>Tokio schedules many tasks on a few \
         threads, and this sentence about {path} is long enough to be kept.</p></article>"
    )
}

fn paths(result: &Research) -> Vec<String> {
    let path = |u: &String| u.rsplit('/').next().unwrap_or_default().to_string();
    result.articles.iter().filter_map(|a| a.url.as_ref()).map(path).collect()
}

#[tokio::test]
async fn a_failed_source_is_replaced_by_the_next_result() {
    let server = Server::start();
    let (result, _) = server.research(&["gone,alfa,bravo,carol"], 2, PATIENCE).await;

    assert_eq!(paths(&result), ["alfa", "bravo"], "{:?}", result.failures);
    assert!(result.failures.iter().any(|(stage, _)| stage.ends_with("/gone")));
    // One replacement for one failure, not a request for everything on offer.
    assert_eq!(server.pages_requested(), 3);
}

#[tokio::test]
async fn a_slow_source_does_not_hold_up_the_rest() {
    let server = Server::start();
    let (result, took) = server.research(&["slow,alfa,bravo,carol"], 2, PATIENCE).await;

    assert_eq!(paths(&result), ["alfa", "bravo"], "{:?}", result.failures);
    assert!(took < SLOW / 2, "waited {took:?}");
    assert!(result.failures.iter().any(|(s, why)| s.ends_with("/slow") && why.contains("dropped")));
}

#[tokio::test]
async fn prompt_sources_cost_no_extra_requests() {
    let server = Server::start();
    let (result, _) = server.research(&["alfa,bravo,carol,delta,eagle,fjord"], 3, PATIENCE).await;

    assert_eq!(paths(&result), ["alfa", "bravo", "carol"]);
    assert_eq!(server.pages_requested(), 3);
}

#[tokio::test]
async fn without_patience_every_source_is_waited_for() {
    let server = Server::start();
    let (result, _) = server.research(&["slow,alfa"], 2, None).await;
    assert_eq!(paths(&result), ["slow", "alfa"], "{:?}", result.failures);
}

#[tokio::test]
async fn half_the_sources_will_do_when_the_rest_are_slow() {
    let server = Server::start();
    let (result, took) = server.research(&["alfa,bravo,slow,slower"], 4, PATIENCE).await;
    assert_eq!(paths(&result), ["alfa", "bravo"], "{:?}", result.failures);
    assert!(took < SLOW / 2, "waited {took:?}");
}

#[tokio::test]
async fn one_source_will_do_in_the_end() {
    let server = Server::start();
    let patience = Some(Duration::from_millis(500));
    let (result, took) = server.research(&["alfa,gone,slow,slower"], 4, patience).await;
    assert_eq!(paths(&result), ["alfa"], "{:?}", result.failures);
    assert!(took >= Duration::from_millis(1500) && took < SLOW, "took {took:?}");
}

#[tokio::test]
async fn a_site_that_wants_a_pause_gives_way_to_others() {
    let server = Server::start();
    let research = |feed: &str| {
        let pipeline = Pipeline::builder()
            .fetch(FetchConfig {
                allow_private_hosts: true,
                respect_robots: false,
                per_host_delay: Duration::from_secs(3),
                ..Default::default()
            })
            .search(SearchConfig {
                providers: vec![Provider::Rss(format!("{}/feed/{feed}", server.base))],
                ..Default::default()
            })
            .build()
            .expect("pipeline");
        async move { pipeline.research("tokio", 1).await }
    };
    // The feed took the first turn at 127.0.0.1, and `localhost` is another
    // host as far as queueing goes.
    let start = Instant::now();
    let result = research("alfa,localhost").await;
    assert_eq!(paths(&result), ["localhost"], "{:?}", result.failures);
    assert!(start.elapsed() < Duration::from_secs(2), "waited {:?}", start.elapsed());

    // With nowhere else to go, the wait is worth it.
    let result = research("alfa").await;
    assert_eq!(paths(&result), ["alfa"], "{:?}", result.failures);
}

#[tokio::test]
async fn a_slow_provider_is_left_behind_once_another_has_answered() {
    let server = Server::start();
    let (result, took) = server.research(&["slow-feed", "alfa,bravo"], 2, PATIENCE).await;

    assert_eq!(paths(&result), ["alfa", "bravo"], "{:?}", result.failures);
    assert!(took < SLOW / 2, "waited {took:?}");
    assert!(result.failures.iter().any(|(_, why)| why.contains("no answer within")));
}

#[tokio::test]
async fn a_slow_provider_is_waited_for_when_it_is_the_only_one() {
    let server = Server::start();
    let (result, _) = server.research(&["slow-feed,alfa"], 1, PATIENCE).await;
    assert_eq!(result.articles.len(), 1, "{:?}", result.failures);
}
