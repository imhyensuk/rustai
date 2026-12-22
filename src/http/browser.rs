//! Conditional headless-Chrome fallback.
//!
//! This exists for the minority of pages that ship an empty shell and build the
//! document in JavaScript. It is deliberately awkward to reach: a render costs
//! roughly a hundred fetches in both time and memory, so [`super::needs_javascript`]
//! has to say yes first.
//!
//! One browser process is shared for the life of the program (two, if both
//! settings of `allow_private_hosts` are used) and started on first use,
//! because process startup — not navigation — is what actually costs. Call
//! [`shutdown`] before exiting: a static is never dropped, so Chrome would
//! otherwise outlive the program.

use std::sync::Arc;
use std::time::Duration;

use chromiumoxide::browser::{Browser, BrowserConfig};
use futures_util::StreamExt;
use tokio::sync::{Mutex, OnceCell};
use tokio::task::JoinHandle;

use super::gate;
use crate::error::{Error, Result};

struct Instance {
    browser: Mutex<Option<Browser>>,
    pump: Mutex<Option<JoinHandle<()>>>,
    gate: Option<JoinHandle<()>>,
    profile: std::path::PathBuf,
}

/// Behind the gate, and without it. The proxy is fixed when Chrome starts, so
/// a client that may reach internal hosts cannot share one that may not.
static GATED: OnceCell<Arc<Instance>> = OnceCell::const_new();
static OPEN: OnceCell<Arc<Instance>> = OnceCell::const_new();

async fn instance(launch_timeout: Duration, allow_private: bool) -> Result<Arc<Instance>> {
    let cell = if allow_private { &OPEN } else { &GATED };
    cell.get_or_try_init(|| async {
        let mut builder = BrowserConfig::builder()
            .new_headless_mode()
            .launch_timeout(launch_timeout)
            .request_timeout(launch_timeout)
            .viewport(None)
            // Without the dashes, which `chromiumoxide` adds. Given them, it
            // produces `----disable-gpu`, and Chrome ignores that silently.
            .args(["disable-gpu", "blink-settings=imagesEnabled=false"]);

        // Chrome refuses a profile another Chrome has open, so a shared one
        // would let a single forgotten browser stop every later run.
        let profile = std::env::temp_dir()
            .join(format!("rustai-chrome-{}-{allow_private}", std::process::id()));
        builder = builder.user_data_dir(&profile);

        let gate = if allow_private {
            None
        } else {
            let (addr, task) = gate::start(super::is_internal_ip)
                .await
                .map_err(|e| Error::Browser(e.to_string()))?;
            builder = builder.args([
                format!("proxy-server=http://{addr}"),
                // Chrome never proxies loopback unless told to.
                "proxy-bypass-list=<-loopback>".into(),
                // The other way out: WebRTC speaks UDP, past any proxy.
                "webrtc-ip-handling-policy=disable_non_proxied_udp".into(),
                "force-webrtc-ip-handling-policy".into(),
            ]);
            Some(task)
        };

        // Chrome's sandbox is the boundary between a renderer exploit on a
        // page we did not write and this process, and this fallback exists
        // precisely to run untrusted JavaScript. Dropping it is only
        // defensible where the kernel will refuse it anyway -- root in a
        // container -- so that case has to ask.
        if std::env::var_os("RUSTAI_CHROME_NO_SANDBOX").is_some() {
            builder = builder.no_sandbox();
        }

        let config = builder.build().map_err(Error::Browser)?;

        let (browser, mut handler) = Browser::launch(config).await.map_err(|e| {
            // The next render tries again, with a gate of its own.
            if let Some(gate) = &gate {
                gate.abort();
            }
            Error::Browser(e.to_string())
        })?;

        // The handler stream *is* the CDP connection: nothing works unless
        // something keeps polling it.
        let pump = tokio::spawn(async move { while handler.next().await.is_some() {} });

        Ok::<_, Error>(Arc::new(Instance {
            browser: Mutex::new(Some(browser)),
            pump: Mutex::new(Some(pump)),
            gate,
            profile,
        }))
    })
    .await
    .cloned()
}

/// Render `url` and return the DOM after scripts have run.
///
/// Unless `allow_private`, nothing the page does can reach an internal address.
pub async fn render(url: &str, timeout: Duration, allow_private: bool) -> Result<String> {
    let inst = instance(timeout, allow_private).await?;
    let page = {
        let guard = inst.browser.lock().await;
        let browser =
            guard.as_ref().ok_or_else(|| Error::Browser("browser is shut down".into()))?;
        browser.new_page(url).await.map_err(|e| Error::Browser(e.to_string()))?
    };

    let html = tokio::time::timeout(timeout, async {
        page.wait_for_navigation().await.map_err(|e| Error::Browser(e.to_string()))?;
        // Navigation completing is not the same as the app having rendered;
        // a short settle beats a fragile selector wait on an unknown page.
        tokio::time::sleep(Duration::from_millis(600)).await;
        page.content().await.map_err(|e| Error::Browser(e.to_string()))
    })
    .await
    .map_err(|_| Error::Browser(format!("render timed out after {timeout:?}")))?;

    let _ = page.close().await;
    html
}

/// Stop the shared browser, if one was started.
pub async fn shutdown() {
    for inst in [&GATED, &OPEN].into_iter().filter_map(OnceCell::get) {
        if let Some(mut browser) = inst.browser.lock().await.take() {
            let _ = browser.close().await;
            let _ = browser.wait().await;
        }
        if let Some(pump) = inst.pump.lock().await.take() {
            pump.abort();
        }
        if let Some(gate) = &inst.gate {
            gate.abort();
        }
        let _ = std::fs::remove_dir_all(&inst.profile);
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    /// Needs Chrome and the network, so it runs only when asked for:
    /// `cargo test --features browser -- --ignored`
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs Chrome and the network"]
    async fn a_page_cannot_reach_an_internal_address() {
        static HITS: AtomicUsize = AtomicUsize::new(0);
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                HITS.fetch_add(1, Ordering::SeqCst);
                let _ = stream.read(&mut [0; 4096]);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\nsecret",
                );
            }
        });
        // An address bar, a frame, a script and a name that resolves inward.
        let page = format!(
            "data:text/html,<iframe src='http://127.0.0.1:{port}/frame'></iframe>\
             <iframe src='http://127.0.0.1.nip.io:{port}/dns'></iframe>\
             <script>fetch('http://localhost:{port}/fetch',{{mode:'no-cors'}})</script>"
        );
        let direct = format!("http://127.0.0.1:{port}/direct");
        let timeout = Duration::from_secs(20);

        let _ = render(&page, timeout, false).await;
        let _ = render(&direct, timeout, false).await;
        let escaped = HITS.load(Ordering::SeqCst);
        let public = render("https://example.com/", timeout, false).await;
        // The same requests do arrive when allowed, so a zero means something.
        let allowed = render(&direct, timeout, true).await;
        let _ = render(&page, timeout, true).await;
        // Before anything can panic, or a failure leaves Chrome running.
        shutdown().await;

        assert_eq!(escaped, 0, "the page got through");
        assert!(public.unwrap().contains("Example Domain"));
        assert!(allowed.unwrap().contains("secret"));
        assert!(HITS.load(Ordering::SeqCst) >= 3, "{HITS:?}");
    }
}
