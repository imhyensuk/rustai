//! Sites whose own API gives more than their pages do.
//!
//! Stack Overflow answers a crawler with a 403, Europe PMC serves an empty
//! shell that JavaScript fills in, and an arXiv link leads to an abstract with
//! the paper one click away. All three publish the content through a documented
//! interface as well, so [`read`] asks there first and falls back to the page.
//!
//! What comes back is a [`Page`] of HTML, so extraction and ranking treat it
//! like any other.

use std::sync::LazyLock;
use std::time::Duration;

use futures_util::future::{Either, select};
use html_escape::encode_text;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use quick_xml::events::Event;
use regex::Regex;
use serde_json::Value;
use url::Url;

use crate::error::{Error, Result};
use crate::http::{Fetcher, Page};
use crate::search::xml;

/// Asks Stack Exchange for a question with its answers in one request. Made by
/// `/filters/create`; these never expire.
const STACK_FILTER: &str = "!))7cw-M)*v3TwYHgM5_KpB6)oV.(MSXS1N1";
/// Beyond the first few, answers mostly repeat one another.
const MAX_ANSWERS: usize = 5;

const EUROPE_PMC: &str = "https://www.ebi.ac.uk/europepmc/webservices/rest";
/// The same articles, from the archive Europe PMC mirrors. Asked for the text
/// because it answers in about a second, where the mirror took five in the
/// median and forty-eight at worst.
const NCBI: &str = "https://eutils.ncbi.nlm.nih.gov/entrez/eutils/efetch.fcgi";
/// The abstract is already in hand, so a slow day costs the full text only.
const FULL_TEXT_PATIENCE: Duration = Duration::from_secs(6);

#[derive(Debug, PartialEq)]
enum Source {
    Stack {
        site: String,
        id: String,
    },
    Arxiv(String),
    /// An article in PubMed Central, by number.
    Pmc(String),
    /// A Europe PMC search that matches one record.
    Paper(String),
    /// Possibly in Europe PMC, which covers the life sciences and little else.
    Doi(String),
}

fn identify(url: &Url) -> Option<Source> {
    let host = url.host_str()?.trim_start_matches("www.");
    let path = url.path().trim_matches('/');
    let parts: Vec<&str> = path.split('/').collect();
    let number = |s: &&str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());

    if let Some(site) = stack_site(host) {
        return match parts[..] {
            ["questions" | "q", id, ..] if number(&id) => {
                Some(Source::Stack { site, id: id.into() })
            }
            _ => None,
        };
    }
    match (host, &parts[..]) {
        ("arxiv.org" | "export.arxiv.org", ["abs" | "pdf" | "html", id @ ..]) => {
            let id = id.join("/");
            arxiv_id(id.trim_end_matches(".pdf"))
        }
        ("europepmc.org", ["article" | "abstract", source, id, ..]) => {
            match source.to_ascii_uppercase().as_str() {
                "PMC" => pmc(id),
                source if is_plain(source) && is_plain(id) => {
                    Some(Source::Paper(format!("ext_id:{id} src:{source}")))
                }
                _ => None,
            }
        }
        ("europepmc.org", ["articles", id, ..])
        | ("pmc.ncbi.nlm.nih.gov", ["articles", id, ..])
        | ("ncbi.nlm.nih.gov", ["pmc", "articles", id, ..]) => pmc(id),
        ("pubmed.ncbi.nlm.nih.gov", [id, ..]) if number(id) => {
            Some(Source::Paper(format!("ext_id:{id} src:MED")))
        }
        ("doi.org" | "dx.doi.org", _) if path.starts_with("10.") => {
            let doi = percent_encoding::percent_decode_str(path).decode_utf8().ok()?;
            match doi.to_ascii_lowercase().strip_prefix("10.48550/arxiv.") {
                Some(id) => arxiv_id(id),
                None if doi.contains('"') => None,
                None => Some(Source::Doi(doi.into_owned())),
            }
        }
        _ => None,
    }
}

/// The API's name for a Stack Exchange site.
fn stack_site(host: &str) -> Option<String> {
    let site = match host {
        "stackoverflow.com" => "stackoverflow",
        "superuser.com" => "superuser",
        "serverfault.com" => "serverfault",
        "askubuntu.com" => "askubuntu",
        "mathoverflow.net" => "mathoverflow.net",
        // `ko.stackoverflow.com`, and the rest of the network.
        _ if host.ends_with(".stackoverflow.com") => host.strip_suffix(".com")?,
        _ => host.strip_suffix(".stackexchange.com")?,
    };
    Some(site.to_string())
}

fn is_plain(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

fn pmc(id: &str) -> Option<Source> {
    let digits = id.trim_start_matches(['P', 'M', 'C', 'p', 'm', 'c']);
    is_plain(digits).then(|| Source::Pmc(digits.to_string()))
}

fn arxiv_id(id: &str) -> Option<Source> {
    let known = |c: char| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '/');
    (id.contains(|c: char| c.is_ascii_digit()) && id.chars().all(known))
        .then(|| Source::Arxiv(id.to_string()))
}

/// Fetch a page, through the site's API where that says more.
pub(crate) async fn read(fetcher: &Fetcher, url: &str) -> Result<Page> {
    let source = Url::parse(url).ok().as_ref().and_then(identify);
    match source {
        None => fetcher.fetch(url).await,
        Some(Source::Stack { site, id }) => match stack(fetcher, url, &site, &id).await {
            Ok(page) => Ok(page),
            Err(_) => fetcher.fetch(url).await,
        },
        Some(Source::Arxiv(id)) => arxiv(fetcher, url, &id).await,
        // The archive itself, which has the title and abstract too. Going by way
        // of a search first would add a second to learn nothing.
        Some(Source::Pmc(number)) => match full_text(fetcher, url, &number).await {
            Ok(found) => Ok(found.page),
            Err(_) => fetcher.fetch(url).await,
        },
        Some(Source::Paper(query)) => match paper(fetcher, url, &query).await {
            Ok(found) => Ok(found.page),
            Err(_) => fetcher.fetch(url).await,
        },
        Some(Source::Doi(doi)) => {
            // Most DOIs are not in Europe PMC, so the publisher's page is
            // fetched meanwhile rather than after.
            let query = format!("DOI:\"{doi}\"");
            let lookup = std::pin::pin!(paper(fetcher, url, &query));
            let landing = std::pin::pin!(fetcher.fetch(url));
            let (found, landing) = match select(lookup, landing).await {
                Either::Left((Ok(found), _)) if found.full => return Ok(found.page),
                Either::Left((found, landing)) => (found, landing.await),
                Either::Right((landing, lookup)) => (lookup.await, landing),
            };
            match (found, landing) {
                (Ok(found), Ok(landing)) if found.full || says_less(&landing, &found.page) => {
                    Ok(found.page)
                }
                (Ok(found), Err(_)) => Ok(found.page),
                (_, landing) => landing,
            }
        }
    }
}

fn says_less(a: &Page, b: &Page) -> bool {
    let len = |p: &Page| crate::parse::extract(&p.body, None).map_or(0, |a| a.text.len());
    len(a) < len(b)
}

/// Dress an API's answer as the page it stands in for.
fn as_page(url: &str, title: &str, body: &str) -> Page {
    Page {
        url: url.to_string(),
        final_url: url.to_string(),
        status: 200,
        content_type: Some("text/html".into()),
        // The title is already escaped by every API used here.
        body: format!(
            "<html><head><title>{title}</title></head><body><article><h1>{title}</h1>{body}\
             </article></body></html>"
        ),
        elapsed_ms: 0,
        rendered: false,
    }
}

// ------------------------------------------------------------ Stack Exchange

async fn stack(fetcher: &Fetcher, url: &str, site: &str, id: &str) -> Result<Page> {
    let filter = utf8_percent_encode(STACK_FILTER, NON_ALPHANUMERIC);
    let api =
        format!("https://api.stackexchange.com/2.3/questions/{id}?site={site}&filter={filter}");
    let reply = parse_json(&fetcher.fetch_api(&api).await?.body)?;
    // Ignoring this gets an address banned.
    if let Some(seconds) = reply["backoff"].as_u64() {
        crate::http::hold("api.stackexchange.com", Duration::from_secs(seconds));
    }
    let (title, body) = render_question(&reply["items"][0])
        .ok_or_else(|| Error::provider("stackexchange", "no such question"))?;
    Ok(as_page(url, &title, &body))
}

/// The question, then its answers, the accepted one first.
fn render_question(item: &Value) -> Option<(String, String)> {
    let mut out = item["body"].as_str()?.to_string();
    let mut answers: Vec<&Value> = item["answers"].as_array().into_iter().flatten().collect();
    answers.sort_by_key(|a| {
        let accepted = a["is_accepted"].as_bool().unwrap_or(false);
        std::cmp::Reverse((accepted, a["score"].as_i64().unwrap_or(0)))
    });
    for answer in answers.into_iter().take(MAX_ANSWERS) {
        let kind =
            if answer["is_accepted"] == Value::Bool(true) { "Accepted answer" } else { "Answer" };
        let who = answer["owner"]["display_name"].as_str().unwrap_or("a deleted user");
        out.push_str(&format!(
            "<h2>{kind} by {who} (score {})</h2>{}",
            answer["score"].as_i64().unwrap_or(0),
            answer["body"].as_str().unwrap_or_default(),
        ));
    }
    Some((item["title"].as_str()?.to_string(), out))
}

fn parse_json(body: &str) -> Result<Value> {
    serde_json::from_str(body).map_err(|e| Error::Parse(e.to_string()))
}

// --------------------------------------------------------------------- arXiv

async fn arxiv(fetcher: &Fetcher, url: &str, id: &str) -> Result<Page> {
    match fetcher.fetch(&format!("https://arxiv.org/html/{id}")).await {
        Ok(page) => return Ok(page),
        // Asked not to, so neither is the abstract page fetched behind its back.
        // Or asked to wait, and the caller would rather not.
        Err(e @ (Error::RobotsDenied(_) | Error::Queued { .. })) => return Err(e),
        Err(_) => {}
    }
    // No HTML version. The abstract page would answer too, fifteen seconds from
    // now: that is the delay arXiv asks for between requests to its site.
    let api = format!("https://export.arxiv.org/api/query?id_list={id}");
    let feed = fetcher.fetch_api(&api).await?;
    let entry = crate::search::parse_rss(&feed.body)?
        .into_iter()
        .find(|e| !e.summary.is_empty())
        .ok_or_else(|| Error::provider("arxiv", format!("no paper {id}")))?;
    let summary = format!("<p>{}</p>", encode_text(&entry.summary));
    Ok(as_page(url, &encode_text(&entry.title), &summary))
}

// ---------------------------------------------------------------- Europe PMC

struct Paper {
    page: Page,
    /// Whether this is the paper, or only its abstract.
    full: bool,
}

async fn paper(fetcher: &Fetcher, url: &str, query: &str) -> Result<Paper> {
    let query = utf8_percent_encode(query, NON_ALPHANUMERIC);
    let api = format!("{EUROPE_PMC}/search?format=json&resultType=core&pageSize=1&query={query}");
    let reply = parse_json(&fetcher.fetch_api(&api).await?.body)?;
    let record = &reply["resultList"]["result"][0];
    let title =
        record["title"].as_str().ok_or_else(|| Error::provider("europepmc", "no such record"))?;
    let summary = record["abstractText"].as_str().unwrap_or_default();

    if let (Some(id), Some("Y")) = (record["pmcid"].as_str(), record["isOpenAccess"].as_str()) {
        let number = id.trim_start_matches("PMC");
        if let Ok(found) = full_text(fetcher, url, number).await
            && found.full
        {
            return Ok(found);
        }
    }
    if summary.is_empty() {
        return Err(Error::provider("europepmc", "a record with no abstract"));
    }
    Ok(Paper { page: as_page(url, title, &format!("<p>{summary}</p>")), full: false })
}

async fn full_text(fetcher: &Fetcher, url: &str, number: &str) -> Result<Paper> {
    let api = format!("{NCBI}?db=pmc&id={number}&tool=rustai");
    let reply = tokio::time::timeout(FULL_TEXT_PATIENCE, fetcher.fetch_api(&api))
        .await
        .map_err(|_| Error::provider("ncbi", "too slow"))??;
    let article = read_jats(&reply.body);
    if article.html.is_empty() {
        return Err(Error::provider("ncbi", format!("nothing to read in PMC{number}")));
    }
    Ok(Paper { page: as_page(url, &article.title, &article.html), full: article.full })
}

#[derive(Default)]
struct Jats {
    /// Escaped.
    title: String,
    html: String,
    /// Whether there was a body, and not only an abstract.
    full: bool,
}

/// The title, abstract and body of a JATS article, as HTML.
///
/// JATS nests `<sec><title>` where HTML numbers its headings, and otherwise
/// shares most of its vocabulary. Reference markers go: `[12]` in the middle of
/// a sentence points at a list that is not here.
fn read_jats(source: &str) -> Jats {
    static EMPTIED: LazyLock<Regex> = LazyLock::new(|| {
        // What is left of `<sup>1,2</sup>` or `[3–5]` without its numbers.
        Regex::new(r"<sup>[\s,;–—-]*</sup>|\s?[\[(][\s,;–—-]*[\])]").expect("static regex")
    });
    let mut reader = xml::reader_for(source);
    let mut article = Jats::default();
    let mut out = String::new();
    // Which of the three this is, or none: `front` and `back` hold much else.
    let mut part: Option<Part> = None;
    let mut depth = 1usize;
    // How deep inside something unwanted; its children are unwanted too.
    let mut skipping = 0usize;
    let mut in_caption = false;
    loop {
        match reader.read_event() {
            Ok(Event::Start(e)) => {
                let name = xml::local_name(e.name().as_ref());
                let Some(current) = part else {
                    part = match name.as_str() {
                        "article-title" if article.title.is_empty() => Some(Part::Title),
                        // A paper may add a graphical one, or a plain-language one.
                        "abstract" if out.is_empty() => {
                            out.push_str("<h2>Abstract</h2>");
                            depth = 2;
                            Some(Part::Abstract)
                        }
                        "body" => {
                            article.full = true;
                            depth = 1;
                            Some(Part::Body)
                        }
                        "back" => break,
                        _ => None,
                    };
                    continue;
                };
                // The abstract's own title is "Abstract".
                let repeated = current == Part::Abstract && depth == 2 && name == "title";
                if skipping > 0 || repeated || unwanted(&name, &e) {
                    skipping += 1;
                    continue;
                }
                depth += usize::from(name == "sec");
                in_caption |= name == "caption";
                // A title is plain text wherever it is going.
                if current != Part::Title
                    && let Some(tag) = html_tag(&name, depth, in_caption)
                {
                    out.push_str(&format!("<{tag}>"));
                }
            }
            Ok(Event::End(e)) => {
                let name = xml::local_name(e.name().as_ref());
                if skipping > 0 {
                    skipping -= 1;
                    continue;
                }
                match (part, name.as_str()) {
                    (None, _) => {}
                    (Some(Part::Title), "article-title") | (Some(Part::Abstract), "abstract") => {
                        part = None
                    }
                    (Some(Part::Title), _) => {}
                    (Some(Part::Body), "body") => break,
                    _ => {
                        if let Some(tag) = html_tag(&name, depth, in_caption) {
                            out.push_str(&format!("</{tag}>"));
                        }
                        depth -= usize::from(name == "sec" && depth > 1);
                        in_caption &= name != "caption";
                    }
                }
            }
            Ok(Event::Text(t)) if skipping == 0 => {
                let text = encode_text(t.as_ref() as &str);
                match part {
                    Some(Part::Title) => article.title.push_str(&text),
                    Some(_) => out.push_str(&text),
                    None => {}
                }
            }
            Ok(Event::GeneralRef(r)) if skipping == 0 => {
                let text = xml::resolve_ref(&r);
                match part {
                    Some(Part::Title) => article.title.push_str(&encode_text(&text)),
                    Some(_) => out.push_str(&encode_text(&text)),
                    None => {}
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
    }
    article.title = article.title.split_whitespace().collect::<Vec<_>>().join(" ");
    article.html = EMPTIED.replace_all(&out, "").into_owned();
    article
}

#[derive(Clone, Copy, PartialEq)]
enum Part {
    Title,
    Abstract,
    Body,
}

fn unwanted(name: &str, e: &quick_xml::events::BytesStart<'_>) -> bool {
    match name {
        // Formulas arrive twice, as TeX and as MathML; the second is kept.
        "tex-math" | "graphic" | "media" | "supplementary-material" | "object-id" => true,
        "xref" => xml::attr(e, "ref-type").as_deref() == Some("bibr"),
        _ => false,
    }
}

fn html_tag(name: &str, depth: usize, in_caption: bool) -> Option<&'static str> {
    Some(match name {
        // A figure's title names the figure, not a section.
        "title" if in_caption => "p",
        "title" => ["h2", "h3", "h4", "h5", "h6"][depth.saturating_sub(2).min(4)],
        "p" => "p",
        "list" => "ul",
        "list-item" => "li",
        "disp-quote" => "blockquote",
        "preformat" | "code" => "pre",
        "italic" => "em",
        "bold" => "strong",
        "sub" => "sub",
        "sup" => "sup",
        "math" => "math",
        "table" => "table",
        "thead" => "thead",
        "tbody" => "tbody",
        "tr" => "tr",
        "th" => "th",
        "td" => "td",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(url: &str) -> Option<Source> {
        identify(&Url::parse(url).unwrap())
    }

    #[test]
    fn urls_are_matched_to_the_api_that_serves_them() {
        let stack = |site: &str| Some(Source::Stack { site: site.into(), id: "42".into() });
        assert_eq!(of("https://stackoverflow.com/questions/42/a-title#x"), stack("stackoverflow"));
        assert_eq!(of("https://ko.stackoverflow.com/q/42"), stack("ko.stackoverflow"));
        assert_eq!(of("https://dba.stackexchange.com/questions/42"), stack("dba"));

        let arxiv = |id: &str| Some(Source::Arxiv(id.into()));
        assert_eq!(of("http://arxiv.org/abs/2310.06839v2"), arxiv("2310.06839v2"));
        assert_eq!(of("https://arxiv.org/pdf/2310.06839.pdf"), arxiv("2310.06839"));
        assert_eq!(of("https://arxiv.org/abs/hep-th/9901001"), arxiv("hep-th/9901001"));
        assert_eq!(of("https://doi.org/10.48550/arXiv.2310.06839"), arxiv("2310.06839"));

        let paper = |q: &str| Some(Source::Paper(q.into()));
        assert_eq!(
            of("https://europepmc.org/article/MED/43200519"),
            paper("ext_id:43200519 src:MED")
        );
        assert_eq!(of("https://europepmc.org/article/PMC/PMC97"), Some(Source::Pmc("97".into())));
        assert_eq!(
            of("https://pmc.ncbi.nlm.nih.gov/articles/PMC97/"),
            Some(Source::Pmc("97".into()))
        );
        assert_eq!(
            of("https://www.ncbi.nlm.nih.gov/pmc/articles/PMC97/"),
            Some(Source::Pmc("97".into()))
        );
        assert_eq!(of("https://pubmed.ncbi.nlm.nih.gov/97/"), paper("ext_id:97 src:MED"));
        assert_eq!(of("https://doi.org/10.1/a%2Fb"), Some(Source::Doi("10.1/a/b".into())));
    }

    #[test]
    fn other_pages_are_left_alone() {
        for url in [
            "https://stackoverflow.com/questions/tagged/rust",
            "https://stackoverflow.com/users/42",
            "https://arxiv.org/list/cs.CL/recent",
            "https://arxiv.org/abs/",
            "https://europepmc.org/search?query=x",
            "https://notstackoverflow.com/questions/42",
            "https://doi.org/10.1/a%22%20OR%20b",
            "https://example.com/abs/2310.06839",
        ] {
            assert_eq!(of(url), None, "{url}");
        }
    }

    #[test]
    fn the_accepted_answer_leads() {
        let item = serde_json::json!({
            "title": "Why &lt;T&gt;?", "body": "<p>The question.</p>",
            "answers": [
                {"score": 90, "is_accepted": false, "body": "<p>Popular.</p>",
                 "owner": {"display_name": "Ann"}},
                {"score": 3, "is_accepted": true, "body": "<p>Correct.</p>"},
            ],
        });
        let (title, body) = render_question(&item).unwrap();
        let page = as_page("https://stackoverflow.com/q/1", &title, &body);
        let article = crate::parse::extract(&page.body, Some(&page.url)).unwrap();

        assert_eq!(article.title(), Some("Why <T>?"));
        let at = |s: &str| article.text.find(s).unwrap_or_else(|| panic!("{s}: {}", article.text));
        assert!(at("The question.") < at("Accepted answer by a deleted user"));
        assert!(at("Correct.") < at("Answer by Ann (score 90)"));
        assert!(at("Answer by Ann") < at("Popular."));
        assert!(render_question(&Value::Null).is_none());
    }

    #[test]
    fn a_paper_becomes_headed_prose() {
        let xml = r#"<article><front><p>Not this.</p><article-title>On <italic>T</italic> &amp;
            cells</article-title><abstract><title>Abstract</title><p>In short.</p><sec><title>Aim</title><p>To know.</p></sec></abstract>
            <abstract abstract-type="graphical"><p>Not this.</p></abstract></front><body>
            <sec><title>Results</title>
              <p>Cells degrade<sup><xref ref-type="bibr">1</xref>,<xref ref-type="bibr">2</xref></sup>
                 in air [<xref ref-type="bibr">3</xref>], see <xref ref-type="fig">Fig. 1</xref> &amp; T &lt; 5.</p>
              <sec><title>In light</title><p>H<sub>2</sub>O matters.</p>
                <supplementary-material><caption><p>File S1</p></caption></supplementary-material></sec>
              <fig><caption><title>Decay curves.</title></caption></fig>
            </sec><sec><title>Methods</title><p>We measured.</p></sec>
            </body><back><ref-list><p>Nor this.</p></ref-list></back></article>"#;
        let article = read_jats(xml);
        let html = article.html;
        assert_eq!(article.title, "On T &amp; cells");
        assert!(article.full && html.starts_with("<h2>Abstract</h2><p>In short.</p><h3>Aim</h3>"));
        assert!(html.contains("<h2>Results</h2>") && html.contains("<h3>In light</h3>"), "{html}");
        assert!(html.contains("<p>Decay curves.</p>"), "{html}");
        assert!(html.contains("<h2>Methods</h2>"), "depth was not restored: {html}");
        assert!(html.contains("Cells degrade\n") && html.contains("in air, see Fig. 1"), "{html}");
        assert!(html.contains("&amp; T &lt; 5."), "{html}");
        for gone in ["Not this", "Nor this", "File S1", "<sup>"] {
            assert!(!html.contains(gone), "{gone} survived: {html}");
        }
        assert_eq!(read_jats("<article><front/></article>").html, "");
        let only = "<article><front><abstract><p>All there is.</p></abstract></front></article>";
        assert!(!read_jats(only).full && read_jats(only).html.contains("All there is."));
    }
}
