//! Redirect handling, against a server in this process.
//!
//! These exercise the one path the unit tests cannot reach. `fetch_following`
//! walks a redirect chain itself so that each hop gets the `robots.txt` of the
//! host it lands on, the internal-address guard, and that host's pacing — and
//! none of that is observable without a server that records what was asked
//! for. A throwaway script verified it once; this is the version CI runs.
//!
//! Deliberately a hand-rolled listener rather than a mock-HTTP crate: the
//! whole contract is "answer four paths and remember the requests", which is
//! shorter to write than a dependency is to justify.

use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

use rustai_core::Error;
use rustai_core::http::{FetchConfig, Fetcher};

const ARTICLE: &str = "<!doctype html><title>Final</title><article><h1>Final page</h1><p>\
    The destination article body, repeated so that it survives extraction and \
    is long enough that the denoiser treats it as content rather than furniture. \
    The destination article body, repeated so that it survives extraction. \
    The destination article body, repeated so that it survives extraction.</p></article>";

const ROBOTS: &str = "User-agent: *\nDisallow: /disallowed\n";

/// A server that answers the redirect shapes under test and records paths.
struct Server {
    base: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Server {
    fn start() -> Self {
        // Port 0: the OS picks a free one, so parallel test binaries cannot
        // collide on a hard-coded number.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let base = format!("http://{}", listener.local_addr().expect("addr"));
        let seen: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));

        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                // Sequential on purpose: the assertions are about *which*
                // requests arrive, and one connection at a time keeps the
                // recorded order meaningful.
                let _ = handle(stream, &log);
            }
        });

        Server { base, seen }
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.base)
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().expect("lock").clone()
    }

    fn asked_for(&self, path: &str) -> bool {
        self.seen().iter().any(|p| p == path)
    }
}

fn handle(mut stream: TcpStream, seen: &Mutex<Vec<String>>) -> std::io::Result<()> {
    let mut line = String::new();
    BufReader::new(stream.try_clone()?).read_line(&mut line)?;
    let target = line.split_whitespace().nth(1).unwrap_or("/").to_string();
    // As a proxy, it is sent the whole URL and answers for every host.
    let path = target.strip_prefix("http://public.example").unwrap_or(&target).to_string();
    seen.lock().expect("lock").push(path.clone());

    let response = match path.as_str() {
        "/robots.txt" => body(200, "text/plain", ROBOTS),
        "/start" => redirect("/final"),
        "/final" | "/disallowed" => body(200, "text/html", ARTICLE),
        "/loop" => redirect("/loop"),
        "/to-disallowed" => redirect("/disallowed"),
        "/to-metadata" => redirect("http://169.254.169.254/latest/meta-data/"),
        _ => body(404, "text/plain", "no"),
    };
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

fn body(status: u16, content_type: &str, body: &str) -> String {
    format!(
        "HTTP/1.0 {status} X\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n{body}",
        body.len()
    )
}

fn redirect(location: &str) -> String {
    format!(
        "HTTP/1.0 302 Found\r\nLocation: {location}\r\nContent-Length: 0\r\n\
         Connection: close\r\n\r\n"
    )
}

/// Loopback is refused by default, so every test here has to opt in.
fn fetcher(respect_robots: bool) -> Fetcher {
    Fetcher::with_config(FetchConfig {
        allow_private_hosts: true,
        respect_robots,
        per_host_delay: std::time::Duration::ZERO,
        retries: 0,
        ..Default::default()
    })
    .expect("fetcher")
}

#[tokio::test]
async fn a_302_is_followed_to_the_page_it_points_at() {
    let server = Server::start();
    let page = fetcher(false).fetch(&server.url("/start")).await.expect("fetch");

    assert!(page.body.contains("destination article"), "landed on the wrong page");
    // `url` stays what the caller asked for; `final_url` is where it ended up.
    assert_eq!(page.url, server.url("/start"));
    assert_eq!(page.final_url, server.url("/final"));
    assert_eq!(page.status, 200);
}

#[tokio::test]
async fn a_redirect_within_a_host_is_not_paced_twice() {
    let server = Server::start();
    let delay = std::time::Duration::from_secs(3);
    let fetcher = Fetcher::with_config(FetchConfig {
        allow_private_hosts: true,
        respect_robots: false,
        per_host_delay: delay,
        ..Default::default()
    })
    .expect("fetcher");

    let start = std::time::Instant::now();
    fetcher.fetch(&server.url("/start")).await.expect("fetch");
    assert!(start.elapsed() < delay, "waited out the delay between hops");
    // The next request is a new one, and still waits its turn.
    fetcher.fetch(&server.url("/final")).await.expect("fetch");
    assert!(start.elapsed() >= delay, "a separate request was not paced");
}

#[tokio::test]
async fn a_redirect_loop_ends_instead_of_spinning() {
    let server = Server::start();
    let err = fetcher(false).fetch(&server.url("/loop")).await.expect_err("should give up");

    assert!(matches!(err, Error::Network { .. }), "got {err:?}");
    // Bounded by `max_redirects`, not by the loop running out of patience.
    let hits = server.seen().iter().filter(|p| *p == "/loop").count();
    assert_eq!(hits, FetchConfig::default().max_redirects + 1, "walked {hits} hops");
}

#[tokio::test]
async fn robots_is_read_for_the_host_a_redirect_lands_on() {
    let server = Server::start();
    let err = fetcher(true).fetch(&server.url("/to-disallowed")).await.expect_err("denied");

    assert!(matches!(err, Error::RobotsDenied(_)), "got {err:?}");
    assert!(server.asked_for("/robots.txt"), "robots.txt was never read");
    // The point of the whole change: the target is never fetched.
    assert!(!server.asked_for("/disallowed"), "fetched a disallowed redirect target");
}

#[tokio::test]
async fn the_same_target_is_fetched_once_robots_is_switched_off() {
    let server = Server::start();
    let page = fetcher(false).fetch(&server.url("/to-disallowed")).await.expect("fetch");

    assert!(page.body.contains("destination article"));
    assert!(server.asked_for("/disallowed"));
    assert!(!server.asked_for("/robots.txt"), "robots.txt read despite being off");
}

/// The guard is on, and the server stands in for the web by being the proxy:
/// `public.example` is never resolved, so the first hop needs no exemption.
fn through_proxy(server: &Server, host: &str) -> Fetcher {
    let port = server.base.rsplit(':').next().expect("port");
    Fetcher::with_config(FetchConfig {
        proxies: vec![format!("http://{host}:{port}")],
        respect_robots: false,
        per_host_delay: std::time::Duration::ZERO,
        retries: 0,
        ..Default::default()
    })
    .expect("fetcher")
}

#[tokio::test]
async fn a_redirect_into_an_internal_address_is_refused() {
    let server = Server::start();
    let fetcher = through_proxy(&server, "127.0.0.1");

    let err = fetcher.fetch("http://public.example/to-metadata").await.expect_err("refused");
    assert!(matches!(&err, Error::InvalidUrl(u) if u.contains("169.254.169.254")), "got {err:?}");
    // The first hop was made and the second was not.
    assert_eq!(server.seen(), ["/to-metadata"]);
}

#[tokio::test]
async fn a_proxy_on_localhost_works_without_opening_localhost() {
    let server = Server::start();
    let fetcher = through_proxy(&server, "localhost");

    let page = fetcher.fetch("http://public.example/final").await.expect("through the proxy");
    assert!(page.body.contains("destination article"));

    let direct = server.url("/final").replace("127.0.0.1", "localhost");
    assert!(matches!(fetcher.fetch(&direct).await, Err(Error::InvalidUrl(_))));
    assert_eq!(server.seen(), ["/final"]);
}

#[tokio::test]
async fn a_cached_page_makes_no_request_but_is_still_guarded() {
    let server = Server::start();
    let dir = std::env::temp_dir().join(format!("rustai-cached-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let config = |allow_private_hosts, respect_robots| FetchConfig {
        allow_private_hosts,
        respect_robots,
        per_host_delay: std::time::Duration::ZERO,
        retries: 0,
        cache_dir: Some(dir.clone()),
        ..Default::default()
    };
    let build = |cfg| Fetcher::with_config(cfg).expect("fetcher");

    let first = build(config(true, false)).fetch(&server.url("/start")).await.expect("fetch");
    let asked = server.seen().len();
    // A new fetcher, as a second run of a program would have.
    let again = build(config(true, false)).fetch(&server.url("/start")).await.expect("cached");
    assert_eq!((&again.body, &again.final_url), (&first.body, &first.final_url));
    assert_eq!(server.seen().len(), asked, "asked again: {:?}", server.seen());

    // Being on disk does not make it available to a stricter client.
    let strict = build(config(false, false)).fetch(&server.url("/start")).await;
    assert!(matches!(strict, Err(Error::InvalidUrl(_))));
    build(config(true, false)).fetch(&server.url("/disallowed")).await.expect("robots off");
    let polite = build(config(true, true)).fetch(&server.url("/disallowed")).await;
    assert!(matches!(polite, Err(Error::RobotsDenied(_))));

    // A failure is not remembered.
    let fetcher = build(config(true, false));
    for _ in 0..2 {
        assert!(fetcher.fetch(&server.url("/missing")).await.is_err());
    }
    assert_eq!(server.seen().iter().filter(|p| *p == "/missing").count(), 2);
    let _ = std::fs::remove_dir_all(&dir);
}
