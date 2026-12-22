//! The MCP tools against a web server in this process.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rustai_core::http::FetchConfig;
use rustai_core::mcp::Server;
use rustai_core::pipeline::Pipeline;
use rustai_core::search::Provider;
use rustai_core::text::estimate_tokens;
use serde_json::json;

/// Serves `/feed/a,b` as an RSS feed linking to `/a` and `/b`. A path holding
/// `gone` is a 404, and one holding `slow` takes four seconds.
struct Web {
    base: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Web {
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
                    let _ = BufReader::new(stream.try_clone().expect("clone")).read_line(&mut line);
                    let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
                    log.lock().expect("lock").push(path.clone());
                    if path.contains("slow") {
                        std::thread::sleep(Duration::from_secs(4));
                    }
                    let (status, kind, body) = match path.strip_prefix("/feed/") {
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
        Web { base, seen }
    }

    /// The tools, searching the feed that links to `names`.
    fn tools(&self, names: &str) -> Server {
        let fetch = FetchConfig {
            allow_private_hosts: true,
            respect_robots: false,
            per_host_delay: Duration::ZERO,
            retries: 0,
            ..Default::default()
        };
        let mut server =
            Server::new(Pipeline::builder().fetch(fetch).build().expect("build"), 2048);
        server.only_providers = Some(vec![Provider::Rss(format!("{}/feed/{names}", self.base))]);
        server
    }

    fn url(&self, name: &str) -> String {
        format!("{}/{name}", self.base)
    }

    fn requests(&self) -> usize {
        self.seen.lock().expect("lock").len()
    }
}

fn rss(root: &str, names: &str) -> String {
    let items: String = names
        .split(',')
        .filter(|n| !n.is_empty())
        .map(|n| format!("<item><title>tokio</title><link>{root}/{n}</link></item>"))
        .collect();
    format!("<?xml version=\"1.0\"?><rss version=\"2.0\"><channel>{items}</channel></rss>")
}

/// `two` says something else, or the second source would be dropped as a copy
/// of the first. `long` buries the usual sentence under forty others.
fn page(path: &str) -> String {
    let filler: String = (0..if path.contains("long") { 40 } else { 0 })
        .map(|i| format!("<p>Recipe {i} wants paprika bloomed in {i} spoons of fat first.</p>"))
        .collect();
    let fact = match path {
        "/two" => "Tokio timers fire from a wheel with six levels, so arming one is cheap.",
        _ => "Tokio schedules many tasks on a few threads, stealing work between them.",
    };
    format!("<title>{path}</title><article><h1>{path}</h1>{filler}<p>{fact}</p></article>")
}

#[tokio::test]
async fn research_returns_framed_sources() {
    let web = Web::start();
    let out = web.tools("one,two").call_research(json!({"question": "tokio"})).await.unwrap();
    assert!(out.starts_with("Reference material from the web."), "{out}");
    for name in ["one", "two"] {
        assert!(out.contains(&web.url(name)), "{out}");
    }
    assert!(out.contains("schedules many tasks") && out.contains("six levels"), "{out}");
    assert!(!out.contains("Skipped"), "{out}");
    assert!(estimate_tokens(&out) <= 2048);
}

#[tokio::test]
async fn one_dead_page_is_reported_not_fatal() {
    let web = Web::start();
    let out = web.tools("one,gone").call_research(json!({"question": "tokio"})).await.unwrap();
    assert!(out.contains(&format!("Skipped: {} (http 404)", web.url("gone"))), "{out}");
}

#[tokio::test]
async fn all_pages_dead_is_an_error() {
    let web = Web::start();
    let err =
        web.tools("gone1,gone2").call_research(json!({"question": "tokio"})).await.unwrap_err();
    assert!(err.contains("404"), "{err}");
    let err = web.tools("").call_read(json!({"urls": [web.url("gone")]})).await.unwrap_err();
    assert!(err.contains("404"), "{err}");
}

#[tokio::test]
async fn no_results_suggests_rewording() {
    let web = Web::start();
    let err = web.tools("").call_research(json!({"question": "tokio"})).await.unwrap_err();
    assert!(err.contains("rephras"), "{err}");
}

#[tokio::test]
async fn bad_arguments_are_refused_before_any_request() {
    let web = Web::start();
    let tools = web.tools("one");
    for args in [json!({"question": "  "}), json!({}), json!({"question": null})] {
        assert!(tools.call_research(args).await.unwrap_err().contains("question"));
    }
    let err = tools.call_research(json!({"question": "x", "scope": "news"})).await.unwrap_err();
    assert!(err.contains("academic"), "{err}");
    let six: Vec<String> = (0..6).map(|i| web.url(&i.to_string())).collect();
    for args in [json!({"urls": []}), json!({"urls": six}), json!({})] {
        assert!(tools.call_read(args).await.unwrap_err().contains("1 to 5"));
    }
    assert_eq!(web.requests(), 0);
}

#[tokio::test]
async fn read_drops_duplicate_urls() {
    let web = Web::start();
    let urls = [web.url("one"), web.url("one"), web.url("one#part")];
    let out = web.tools("").call_read(json!({"urls": urls})).await.unwrap();
    assert_eq!(web.requests(), 1);
    assert_eq!(out.matches("schedules many tasks").count(), 1);
}

#[tokio::test]
async fn read_with_a_question_keeps_the_relevant_part() {
    let web = Web::start();
    let mut args = json!({"urls": [web.url("long")], "max_tokens": 256});
    let start = web.tools("").call_read(args.clone()).await.unwrap();
    assert!(start.contains("Recipe 0") && !start.contains("schedules many tasks"), "{start}");
    args["question"] = json!("how are tasks scheduled on threads");
    let part = web.tools("").call_read(args).await.unwrap();
    assert!(part.contains("schedules many tasks"), "{part}");
}

#[tokio::test]
async fn loose_arguments_are_understood() {
    let web = Web::start();
    let tools = web.tools("one");
    let url = web.url("one");
    for args in [
        json!({"urls": url, "max_tokens": "300"}),
        json!({"urls": format!("[\"{url}\"]"), "max_tokens": 300.0, "question": null}),
        json!({"urls": [url], "max_tokens": -5}),
    ] {
        let out = tools.call_read(args).await.unwrap();
        assert!(estimate_tokens(&out) <= 300, "{out}");
    }
    let args = json!({"question": "tokio", "scope": null, "max_tokens": null});
    assert!(tools.call_research(args).await.is_ok());
    let args = json!({"question": "tokio", "scope": "Academic"});
    assert!(tools.call_research(args).await.is_ok());
}

#[tokio::test]
async fn internal_addresses_are_refused() {
    let web = Web::start();
    let tools = Server::new(Pipeline::new().unwrap(), 2048);
    let err = tools.call_read(json!({"urls": [web.url("one")]})).await.unwrap_err();
    assert!(err.contains("internal"), "{err}");
    assert_eq!(web.requests(), 0);
}

#[tokio::test]
async fn one_slow_page_does_not_lose_the_others() {
    let web = Web::start();
    let mut tools = web.tools("");
    tools.page_limit = Duration::from_millis(500);
    let start = Instant::now();
    let args = json!({"urls": [web.url("slow"), web.url("one")]});
    let out = tools.call_read(args).await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(out.contains("schedules many tasks") && out.contains("timed out"), "{out}");
}
