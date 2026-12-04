
//! WebSearch: query a search backend and format the hits.
//!
//! Ported from `src/tools/WebSearchTool/WebSearchTool.ts` and
//! `src/tools/WebSearchTool/adapters/bingAdapter.ts`. Legacy's factory
//! (`adapters/index.ts:15-21`) returns `BingSearchAdapter` unconditionally — the
//! API server-side adapter is not in this legacy tree (`adapters/` holds only
//! `bingAdapter.ts` and `types.ts`) — and [`factory`] reproduces that single
//! choice.
use super::html::decode_entities;
use super::web_fetch::{build_pinned_client, is_binary_content_type, resolve_public_host};
use super::workspace::Workspace;
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::Datelike;
use regex::Regex;
use reqwest::Url;
use serde_json::{Value, json};
use std::io::Read;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

pub const WEB_SEARCH_TOOL_NAME: &str = "WebSearch";

#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
const FETCH_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RESULTS: usize = 50;
/// A Bing HTML result page is a few hundred KB; anything far larger is either
/// broken or hostile, and the scraper must not buffer it without bound.
const MAX_SEARCH_BYTES: usize = 5 * 1024 * 1024;
const MAX_SEARCH_REDIRECTS: usize = 5;
const MAX_QUERY_BYTES: usize = 2048;

/// Browser-like headers so Bing serves the JS-free HTML result page.
const BROWSER_USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36 Edg/131.0.0.0";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchHit {
    pub title: String,
    pub url: String,
    pub snippet: Option<String>,
}

/// A search backend, matching the legacy `WebSearchAdapter` interface.
pub trait SearchBackend: Send + Sync {
    fn search(
        &self,
        query: &str,
        allowed_domains: &[String],
        blocked_domains: &[String],
    ) -> Result<Vec<SearchHit>>;
}

/// `BingSearchAdapter`: fetch the Bing result page and extract `b_algo` blocks.
pub struct BingBackend {
    timeout: Duration,
    base_url: String,
    allow_private_networks: bool,
}

impl BingBackend {
    #[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
    pub fn new(timeout: Duration) -> Result<Self> {
        Self::with_base_url(timeout, "https://www.bing.com")
    }

    /// Point the scraper at another origin (test seam for a local server).
    pub fn with_base_url(timeout: Duration, base_url: impl Into<String>) -> Result<Self> {
        Ok(Self {
            timeout,
            base_url: base_url.into(),
            allow_private_networks: false,
        })
    }

    /// Test-only variant that allows plaintext loopback fixtures. Production
    /// construction keeps the private-network guard enabled.
    pub fn with_base_url_allowing_private(
        timeout: Duration,
        base_url: impl Into<String>,
    ) -> Result<Self> {
        Ok(Self {
            timeout,
            base_url: base_url.into(),
            allow_private_networks: true,
        })
    }
}

/// Legacy's adapter factory (`src/tools/WebSearchTool/adapters/index.ts:15-21`),
/// which returns `new BingSearchAdapter()` for every caller. There is no second
/// adapter to select in this legacy tree, so the single backend is parity.
pub fn factory(timeout: Duration) -> Result<Arc<dyn SearchBackend>> {
    factory_at(timeout, "https://www.bing.com")
}

/// [`factory`] against another origin: the seam the offline fixture drives.
pub fn factory_at(timeout: Duration, base_url: &str) -> Result<Arc<dyn SearchBackend>> {
    Ok(Arc::new(BingBackend::with_base_url(timeout, base_url)?))
}

/// [`factory_at`] with the loopback guard disabled: the offline-fixture seam.
#[allow(dead_code)] // PARK: awaiting wiring (TS->Rust migration)
pub fn factory_at_allowing_private(
    timeout: Duration,
    base_url: &str,
) -> Result<Arc<dyn SearchBackend>> {
    Ok(Arc::new(BingBackend::with_base_url_allowing_private(
        timeout, base_url,
    )?))
}

impl SearchBackend for BingBackend {
    fn search(
        &self,
        query: &str,
        allowed_domains: &[String],
        blocked_domains: &[String],
    ) -> Result<Vec<SearchHit>> {
        if query.len() > MAX_QUERY_BYTES {
            bail!("query is too long");
        }
        let url = format!(
            "{}/search?q={}&setmkt=en-US",
            self.base_url,
            url_encode(query)
        );
        let body = self.get_html(&url)?;
        let html = String::from_utf8_lossy(&body).into_owned();
        let hits = extract_bing_results(&html);
        Ok(hits
            .into_iter()
            .filter(|hit| domain_allowed(&hit.url, allowed_domains, blocked_domains))
            .take(MAX_RESULTS)
            .collect())
    }
}

impl BingBackend {
    /// Fetch the result page, following a bounded number of redirects while
    /// re-checking the scheme, host and resolved address of every hop.
    fn get_html(&self, url: &str) -> Result<Vec<u8>> {
        let mut current = url.to_owned();
        for hop in 0..=MAX_SEARCH_REDIRECTS {
            let parsed = Url::parse(&current).context("invalid search backend URL")?;
            if !matches!(parsed.scheme(), "http" | "https") {
                bail!("search backend returned a non-HTTP URL");
            }
            if !parsed.username().is_empty() || parsed.password().is_some() {
                bail!("search backend returned a URL with embedded credentials");
            }
            let host = parsed.host_str().unwrap_or_default();
            let port = parsed
                .port_or_known_default()
                .context("invalid search backend URL")?;
            let addresses = resolve_public_host(host, port, self.allow_private_networks)?;
            let client = build_pinned_client(
                self.timeout,
                reqwest::redirect::Policy::none(),
                host,
                &addresses,
            )?;
            // The headers mirror legacy `BROWSER_HEADERS` from
            // `bingAdapter.ts`: a Microsoft Edge on macOS fingerprint so Bing
            // serves its JS-free HTML result page. Identity encoding is
            // requested because this build's reqwest has no decompression
            // features; a compressed body would otherwise be unreadable.
            let response = client
                .get(&current)
                .timeout(self.timeout)
                .header(reqwest::header::USER_AGENT, BROWSER_USER_AGENT)
                .header(reqwest::header::ACCEPT_ENCODING, "identity")
                .header(
                    reqwest::header::ACCEPT,
                    "text/html,application/xhtml+xml,application/xml;q=0.9,image/avif,image/webp,image/apng,*/*;q=0.8",
                )
                .header(reqwest::header::ACCEPT_LANGUAGE, "en-US,en;q=0.9")
                .header(reqwest::header::CACHE_CONTROL, "no-cache")
                .header(reqwest::header::PRAGMA, "no-cache")
                .header(
                    "Sec-Ch-Ua",
                    "\"Microsoft Edge\";v=\"131\", \"Chromium\";v=\"131\", \"Not_A Brand\";v=\"24\"",
                )
                .header("Sec-Ch-Ua-Mobile", "?0")
                .header("Sec-Ch-Ua-Platform", "\"macOS\"")
                .header("Sec-Fetch-Dest", "document")
                .header("Sec-Fetch-Mode", "navigate")
                .header("Sec-Fetch-Site", "none")
                .header("Sec-Fetch-User", "?1")
                .header("Upgrade-Insecure-Requests", "1")
                .send()
                .context("could not reach the search backend")?;
            let status = response.status();
            if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
                let location = response
                    .headers()
                    .get(reqwest::header::LOCATION)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                let Some(location) = location else {
                    bail!("search backend redirect is missing Location");
                };
                if hop == MAX_SEARCH_REDIRECTS {
                    bail!("too many search backend redirects");
                }
                current = parsed.join(&location)?.to_string();
                continue;
            }
            if !status.is_success() {
                bail!("search backend returned HTTP {}", status.as_u16());
            }
            if let Some(encoding) = response.headers().get(reqwest::header::CONTENT_ENCODING) {
                let encoding = encoding.to_str().unwrap_or("").trim();
                if !encoding.is_empty() && !encoding.eq_ignore_ascii_case("identity") {
                    bail!("search backend returned an unsupported content encoding");
                }
            }
            let content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            if is_binary_content_type(&content_type) {
                bail!("search backend returned non-text content");
            }
            if let Some(length) = response
                .headers()
                .get(reqwest::header::CONTENT_LENGTH)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.trim().parse::<u64>().ok())
            {
                if length > MAX_SEARCH_BYTES as u64 {
                    bail!("search backend response is too large");
                }
            }
            let mut body = Vec::new();
            response
                .take(MAX_SEARCH_BYTES as u64 + 1)
                .read_to_end(&mut body)
                .context("could not read the search backend response")?;
            if body.len() > MAX_SEARCH_BYTES {
                bail!("search backend response is too large");
            }
            return Ok(body);
        }
        bail!("too many search backend redirects")
    }
}

/// `extractBingResults` from `bingAdapter.ts`.
pub fn extract_bing_results(html: &str) -> Vec<SearchHit> {
    let block_regex = block_regex();
    let link_regex = link_regex();
    let mut results = Vec::new();
    for block in block_regex.captures_iter(html) {
        let Some(block) = block.get(1) else {
            continue;
        };
        let block = block.as_str();
        let Some(link) = link_regex.captures(block) else {
            continue;
        };
        let raw_url = decode_entities(&link[1]);
        let Some(url) = resolve_bing_url(&raw_url) else {
            continue;
        };
        let title = decode_entities(&strip_tags(&link[2])).trim().to_owned();
        results.push(SearchHit {
            title,
            url,
            snippet: extract_snippet(block),
        });
    }
    results
}

fn block_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r#"(?is)<li\s+class="b_algo"[^>]*>(.*?)</li>"#)
            .expect("the Bing block regex is valid")
    })
}

fn link_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r#"(?is)<h2[^>]*>\s*<a[^>]+href="([^"]+)"[^>]*>(.*?)</a>"#)
            .expect("the Bing link regex is valid")
    })
}

fn extract_snippet(block: &str) -> Option<String> {
    for regex in [
        snippet_lineclamp_regex(),
        snippet_caption_paragraph_regex(),
        snippet_caption_regex(),
    ] {
        let Some(captures) = regex.captures(block) else {
            continue;
        };
        let text = decode_entities(&strip_tags(&captures[1])).trim().to_owned();
        if !text.is_empty() {
            return Some(text);
        }
    }
    None
}

fn snippet_lineclamp_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r#"(?is)<p[^>]*class="b_lineclamp[^"]*"[^>]*>(.*?)</p>"#)
            .expect("the Bing snippet regex is valid")
    })
}

fn snippet_caption_paragraph_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r#"(?is)<div[^>]*class="b_caption[^"]*"[^>]*>.*?<p[^>]*>(.*?)</p>"#)
            .expect("the Bing caption regex is valid")
    })
}

fn snippet_caption_regex() -> &'static Regex {
    static REGEX: OnceLock<Regex> = OnceLock::new();
    REGEX.get_or_init(|| {
        Regex::new(r#"(?is)<div[^>]*class="b_caption[^"]*"[^>]*>(.*?)</div>"#)
            .expect("the Bing caption block regex is valid")
    })
}

/// `resolveBingUrl`: unwrap `bing.com/ck/a?...&u=a1<base64url>` redirects and
/// drop Bing-internal or relative links.
pub fn resolve_bing_url(raw_url: &str) -> Option<String> {
    if raw_url.starts_with('/') || raw_url.starts_with('#') {
        return None;
    }
    if let Some(captures) = Regex::new(r"[?&]u=([a-zA-Z0-9+/_=-]+)")
        .ok()
        .and_then(|regex| regex.captures(raw_url))
    {
        let encoded = &captures[1];
        if encoded.len() >= 3 {
            let (prefix, body) = encoded.split_at(2);
            if prefix == "a0" || prefix == "a1" {
                let mut standard = body.replace('-', "+").replace('_', "/");
                while standard.len() % 4 != 0 {
                    standard.push('=');
                }
                if let Ok(decoded) = STANDARD.decode(standard.as_bytes()) {
                    if let Ok(text) = String::from_utf8(decoded) {
                        if text.starts_with("http") {
                            return Some(text);
                        }
                    }
                }
            }
        }
    }
    if !raw_url.contains("bing.com") {
        return Some(raw_url.to_owned());
    }
    None
}

fn strip_tags(html: &str) -> String {
    let bytes = html.as_bytes();
    let mut out = String::with_capacity(html.len());
    let mut index = 0;
    let mut in_tag = false;
    while index < bytes.len() {
        if !in_tag && bytes[index] == b'<' && looks_like_tag(bytes, index) {
            in_tag = true;
            index += 1;
            continue;
        }
        if in_tag {
            if bytes[index] == b'>' {
                in_tag = false;
            }
            index += 1;
            continue;
        }
        let ch = html[index..].chars().next().unwrap_or('\u{fffd}');
        out.push(ch);
        index += ch.len_utf8();
    }
    // A snippet is rendered on one Markdown line; collapse source newlines and
    // control characters rather than letting them break the list structure.
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn looks_like_tag(bytes: &[u8], index: usize) -> bool {
    bytes
        .get(index + 1)
        .is_some_and(|byte| byte.is_ascii_alphabetic() || matches!(byte, b'/' | b'!' | b'?'))
}

fn domain_allowed(url: &str, allowed: &[String], blocked: &[String]) -> bool {
    let Ok(parsed) = Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    let matches = |domain: &String| {
        let domain = domain
            .trim()
            .trim_start_matches('.')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        !domain.is_empty() && (host == domain || host.ends_with(&format!(".{domain}")))
    };
    if !allowed.is_empty() && !allowed.iter().any(matches) {
        return false;
    }
    if !blocked.is_empty() && blocked.iter().any(matches) {
        return false;
    }
    true
}

/// `mapToolResultToToolResultBlockParam` from `WebSearchTool.ts`.
pub fn format_search_results(query: &str, hits: &[SearchHit]) -> String {
    let mut formatted = format!("Web search results for query: \"{query}\"\n\n");
    if hits.is_empty() {
        formatted.push_str("No search results found.\n\n");
    } else {
        formatted.push_str("Links:\n");
        for hit in hits {
            formatted.push_str(&format!("  - [{}]({})", hit.title, hit.url));
            if let Some(snippet) = &hit.snippet {
                formatted.push_str(&format!(": {snippet}"));
            }
            formatted.push('\n');
        }
        formatted.push('\n');
    }
    formatted.push_str(
        "\nREMINDER: You MUST include the sources above in your response to the user using markdown hyperlinks.",
    );
    formatted.trim().to_owned()
}

/// Parse and validate the input, returning `(query, allowed, blocked)`.
pub fn parse_input(input: &Value) -> Result<(String, Vec<String>, Vec<String>)> {
    Workspace::validate_input(input, &["query"], &["allowed_domains", "blocked_domains"])?;
    let query = Workspace::input_str(input, "query")?;
    if query.is_empty() {
        bail!("Error: Missing query");
    }
    if query.chars().count() < 2 {
        bail!("query must be at least 2 characters");
    }
    if query.len() > MAX_QUERY_BYTES {
        bail!("query is too long");
    }
    let domains = |name: &str| -> Result<Vec<String>> {
        match input.get(name) {
            None | Some(Value::Null) => Ok(Vec::new()),
            Some(Value::Array(values)) => values
                .iter()
                .map(|value| {
                    let domain = value
                        .as_str()
                        .map(str::to_owned)
                        .with_context(|| format!("{name} must be an array of strings"))?;
                    let domain = domain.trim().trim_start_matches('.').trim_end_matches('.');
                    if domain.is_empty()
                        || domain.contains('/')
                        || domain.contains(':')
                        || domain.chars().any(char::is_whitespace)
                    {
                        bail!("{name} must contain plain domain names");
                    }
                    Ok(domain.to_owned())
                })
                .collect(),
            Some(_) => bail!("{name} must be an array of strings"),
        }
    };
    let allowed = domains("allowed_domains")?;
    let blocked = domains("blocked_domains")?;
    if !allowed.is_empty() && !blocked.is_empty() {
        bail!("Error: Cannot specify both allowed_domains and blocked_domains in the same request");
    }
    Ok((query.to_owned(), allowed, blocked))
}

/// Execute a `WebSearch` call and return the text for the `tool_result`.
pub fn execute(backend: &dyn SearchBackend, input: &Value) -> Result<String> {
    let (query, allowed, blocked) = parse_input(input)?;
    let hits = backend.search(&query, &allowed, &blocked)?;
    Ok(format_search_results(&query, &hits))
}

/// Percent-encode a query component, matching `encodeURIComponent`.
fn url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z'
            | b'a'..=b'z'
            | b'0'..=b'9'
            | b'-'
            | b'_'
            | b'.'
            | b'!'
            | b'~'
            | b'*'
            | b'\''
            | b'('
            | b')' => out.push(byte as char),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `getWebSearchPrompt` from `WebSearchTool/prompt.ts`.
pub fn web_search_prompt() -> String {
    web_search_prompt_for_month_year(&local_month_year())
}

fn web_search_prompt_for_month_year(month_year: &str) -> String {
    format!(
        concat!(
            "\n- Allows Claude to search the web and use the results to inform responses\n",
            "- Provides up-to-date information for current events and recent data\n",
            "- Returns search result information formatted as search result blocks, including links as markdown hyperlinks\n",
            "- Use this tool for accessing information beyond Claude's knowledge cutoff\n",
            "- Searches are performed automatically within a single API call\n",
            "\nCRITICAL REQUIREMENT - You MUST follow this:\n",
            "  - After answering the user's question, you MUST include a \"Sources:\" section at the end of your response\n",
            "  - In the Sources section, list all relevant URLs from the search results as markdown hyperlinks: [Title](URL)\n",
            "  - This is MANDATORY - never skip including sources in your response\n",
            "  - Example format:\n",
            "\n    [Your answer here]\n",
            "\n    Sources:\n",
            "    - [Source Title 1](https://example.com/1)\n",
            "    - [Source Title 2](https://example.com/2)\n",
            "\nUsage notes:\n",
            "  - Domain filtering is supported to include or block specific websites\n",
            "  - Web search is only available in the US\n",
            "\nIMPORTANT - Use the correct year in search queries:\n",
            "  - The current month is {}. You MUST use this year when searching for recent information, documentation, or current events.\n",
            "  - Example: If the user asks for \"latest React docs\", search for \"React documentation\" with the current year, NOT last year\n",
        ),
        month_year
    )
}

/// `getLocalMonthYear` from `src/constants/common.ts`: "Month YYYY" in the
/// user's local timezone, honoring `CLAUDE_CODE_OVERRIDE_DATE`.
fn local_month_year() -> String {
    month_year_for(std::env::var("CLAUDE_CODE_OVERRIDE_DATE").ok().as_deref())
}

fn month_year_for(override_date: Option<&str>) -> String {
    const MONTH_NAMES: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    let (month, year) = override_date
        .and_then(|value| chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").ok())
        .map(|date| (date.month(), date.year()))
        .unwrap_or_else(|| {
            let now = chrono::Local::now();
            (now.month(), now.year())
        });
    format!("{} {}", MONTH_NAMES[(month - 1) as usize], year)
}

pub(crate) fn definition() -> super::ToolDefinition {
    super::ToolDefinition::new(
        WEB_SEARCH_TOOL_NAME,
        web_search_prompt(),
        json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "minLength": 2, "description": "The search query to use"},
                "allowed_domains": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Only include search results from these domains"
                },
                "blocked_domains": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Never include search results from these domains"
                }
            },
            "required": ["query"],
            "additionalProperties": false
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{net::TcpListener, sync::mpsc, thread};

    struct Fixed(Vec<SearchHit>);

    impl SearchBackend for Fixed {
        fn search(
            &self,
            _query: &str,
            allowed: &[String],
            blocked: &[String],
        ) -> Result<Vec<SearchHit>> {
            Ok(self
                .0
                .iter()
                .filter(|hit| domain_allowed(&hit.url, allowed, blocked))
                .cloned()
                .collect())
        }
    }

    #[test]
    fn extracts_hits_from_bing_markup() {
        let html = r#"<ol id="b_results">
            <li class="b_algo"><h2><a href="https://example.com/a">Example <b>A</b></a></h2>
              <div class="b_caption"><p class="b_lineclamp2">First snippet</p></div></li>
            <li class="b_algo"><h2><a href="/search?q=internal">Internal</a></h2></li>
            <li class="b_algo"><h2><a href="https://www.bing.com/ck/a?u=a1aHR0cHM6Ly90YXJnZXQuZXhhbXBsZS5jb20vcA">Wrapped</a></h2>
              <div class="b_caption"><p>Second snippet</p></div></li>
        </ol>"#;
        let hits = extract_bing_results(html);
        assert_eq!(hits.len(), 2, "{hits:?}");
        assert_eq!(hits[0].title, "Example A");
        assert_eq!(hits[0].url, "https://example.com/a");
        assert_eq!(hits[0].snippet.as_deref(), Some("First snippet"));
        assert_eq!(hits[1].url, "https://target.example.com/p");
        assert_eq!(hits[1].snippet.as_deref(), Some("Second snippet"));
    }

    #[test]
    fn resolves_and_rejects_bing_redirect_urls() {
        assert_eq!(resolve_bing_url("/search?q=x"), None);
        assert_eq!(resolve_bing_url("#anchor"), None);
        assert_eq!(
            resolve_bing_url("https://plain.example.com/x").as_deref(),
            Some("https://plain.example.com/x")
        );
        assert_eq!(
            resolve_bing_url("https://www.bing.com/ck/a?u=a1aHR0cHM6Ly90LmNvbS8").as_deref(),
            Some("https://t.com/")
        );
        assert_eq!(resolve_bing_url("https://www.bing.com/images"), None);
    }

    #[test]
    fn formats_results_exactly_like_the_legacy_tool() {
        let hits = vec![
            SearchHit {
                title: "One".into(),
                url: "https://one.example.com/".into(),
                snippet: Some("first".into()),
            },
            SearchHit {
                title: "Two".into(),
                url: "https://two.example.com/".into(),
                snippet: None,
            },
        ];
        let formatted = format_search_results("rust", &hits);
        assert_eq!(
            formatted,
            "Web search results for query: \"rust\"\n\nLinks:\n  - [One](https://one.example.com/): first\n  - [Two](https://two.example.com/)\n\n\nREMINDER: You MUST include the sources above in your response to the user using markdown hyperlinks."
        );
        let empty = format_search_results("rust", &[]);
        assert_eq!(
            empty,
            "Web search results for query: \"rust\"\n\nNo search results found.\n\n\nREMINDER: You MUST include the sources above in your response to the user using markdown hyperlinks."
        );
    }

    #[test]
    fn validates_queries_and_domain_filters() {
        assert_eq!(
            parse_input(&json!({"query": ""})).unwrap_err().to_string(),
            "Error: Missing query"
        );
        assert!(parse_input(&json!({"query": "a"})).is_err());
        assert!(parse_input(&json!({"query": "ok", "extra": 1})).is_err());
        assert!(parse_input(&json!({"query": "ok", "allowed_domains": [1]})).is_err());
        let error = parse_input(&json!({
            "query": "ok",
            "allowed_domains": ["a.com"],
            "blocked_domains": ["b.com"]
        }))
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "Error: Cannot specify both allowed_domains and blocked_domains in the same request"
        );
        let (query, allowed, blocked) = parse_input(&json!({
            "query": "ok",
            "allowed_domains": ["a.com"]
        }))
        .unwrap();
        assert_eq!(query, "ok");
        assert_eq!(allowed, vec!["a.com".to_string()]);
        assert!(blocked.is_empty());
    }

    #[test]
    fn backend_results_are_domain_filtered_and_rendered() {
        let backend = Fixed(vec![
            SearchHit {
                title: "Keep".into(),
                url: "https://keep.example.com/x".into(),
                snippet: Some("k".into()),
            },
            SearchHit {
                title: "Drop".into(),
                url: "https://drop.example.com/x".into(),
                snippet: None,
            },
        ]);
        let rendered = execute(
            &backend,
            &json!({"query": "q1", "blocked_domains": ["drop.example.com"]}),
        )
        .unwrap();
        assert!(
            rendered.contains("[Keep](https://keep.example.com/x)"),
            "{rendered}"
        );
        assert!(!rendered.contains("Drop"), "{rendered}");
        let allowed_only = execute(
            &backend,
            &json!({"query": "q1", "allowed_domains": ["keep.example.com"]}),
        )
        .unwrap();
        assert!(allowed_only.contains("Keep"), "{allowed_only}");
        assert!(!allowed_only.contains("Drop"), "{allowed_only}");
    }

    #[test]
    fn definition_matches_the_legacy_schema_shape() {
        let definition = definition();
        assert_eq!(definition.name, "WebSearch");
        assert_eq!(definition.input_schema["required"][0], "query");
        assert_eq!(
            definition.input_schema["properties"]["query"]["minLength"],
            2
        );
        assert_eq!(definition.input_schema["additionalProperties"], false);
    }

    #[test]
    fn prompt_matches_the_legacy_literal() {
        let prompt = web_search_prompt();
        // `getWebSearchPrompt()` under bun 1.4.0 is 1308 characters plus the
        // `${currentMonthYear}` substitution ("October 2026" → 12); all-ASCII.
        assert_eq!(prompt.len(), 1308 + local_month_year().len(), "{prompt}");
        assert!(
            prompt.starts_with(
                "\n- Allows Claude to search the web and use the results to inform responses\n"
            ),
            "{prompt}"
        );
        assert!(
            prompt.contains(
                "\n\nCRITICAL REQUIREMENT - You MUST follow this:\n  - After answering the user's question, you MUST include a \"Sources:\" section at the end of your response\n"
            ),
            "{prompt}"
        );
        assert!(
            prompt.contains(
                "  - This is MANDATORY - never skip including sources in your response\n  - Example format:\n\n    [Your answer here]\n\n    Sources:\n    - [Source Title 1](https://example.com/1)\n    - [Source Title 2](https://example.com/2)\n"
            ),
            "{prompt}"
        );
        assert!(
            prompt.contains(
                "\nUsage notes:\n  - Domain filtering is supported to include or block specific websites\n  - Web search is only available in the US\n"
            ),
            "{prompt}"
        );
        assert!(
            prompt.contains(&format!(
                "\nIMPORTANT - Use the correct year in search queries:\n  - The current month is {}. You MUST use this year when searching for recent information, documentation, or current events.\n",
                local_month_year()
            )),
            "{prompt}"
        );
        assert!(
            prompt.ends_with(
                "  - Example: If the user asks for \"latest React docs\", search for \"React documentation\" with the current year, NOT last year\n"
            ),
            "{prompt}"
        );
    }

    #[test]
    fn fixed_month_prompt_matches_the_legacy_capture() {
        let row = include_str!("../../tests/golden/tool_descriptions_legacy.txt")
            .lines()
            .map(|line| line.trim_end_matches('\r'))
            .find(|line| line.starts_with("WebSearch\t"))
            .expect("the legacy capture contains WebSearch");
        let captured: String = serde_json::from_str(
            row.splitn(3, '\t')
                .nth(2)
                .expect("the legacy WebSearch capture has a JSON prompt"),
        )
        .expect("the legacy WebSearch prompt parses");
        assert_eq!(captured.matches("October 2026").count(), 1);
        let expected = captured.replacen("October 2026", "November 2026", 1);
        assert_eq!(web_search_prompt_for_month_year("November 2026"), expected);
    }

    #[test]
    fn month_year_formatting_matches_to_locale_string() {
        assert_eq!(month_year_for(Some("2024-02-15")), "February 2024");
        assert_eq!(month_year_for(Some("not a date")), month_year_for(None));
        assert_eq!(
            month_year_for(Some(&chrono::Local::now().format("%Y-%m-%d").to_string())),
            month_year_for(None)
        );
    }

    /// Serve one response on an ephemeral port and hand the raw request line
    /// and headers back, so header changes can be verified offline.
    fn serve_capturing(
        body: &'static str,
    ) -> (String, mpsc::Receiver<String>, thread::JoinHandle<()>) {
        use std::io::{Read as _, Write as _};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let (sender, receiver) = mpsc::channel();
        let handle = thread::spawn(move || {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            let mut request = Vec::new();
            let mut buffer = [0u8; 4096];
            loop {
                let read = stream.read(&mut buffer).unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buffer[..read]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let _ = sender.send(String::from_utf8_lossy(&request).into_owned());
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        });
        (format!("http://127.0.0.1:{port}"), receiver, handle)
    }

    /// Serve a fixed sequence of pre-built HTTP responses on one ephemeral
    /// port. Relative `Location` headers make redirect fixtures self-contained.
    fn serve_scripted(responses: Vec<String>) -> (String, thread::JoinHandle<()>) {
        use std::io::{Read as _, Write as _};
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            for response in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    return;
                };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            }
        });
        (format!("http://127.0.0.1:{port}"), handle)
    }

    fn http_response(status_line: &str, headers: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status_line}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    #[test]
    fn the_adapter_factory_resolves_to_the_bing_scraper() {
        let html = r#"<li class="b_algo"><h2><a href="https://example.com/f">F</a></h2></li>"#;
        let (base, _requests, handle) = serve_capturing(html);
        let backend = factory_at_allowing_private(Duration::from_secs(5), base.as_str()).unwrap();
        let hits = backend.search("factory", &[], &[]).unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].url, "https://example.com/f");
        handle.join().unwrap();
    }

    #[test]
    fn bing_requests_carry_the_edge_browser_headers() {
        let html = r#"<li class="b_algo"><h2><a href="https://example.com/x">X</a></h2></li>"#;
        let (base, requests, handle) = serve_capturing(html);
        let backend =
            BingBackend::with_base_url_allowing_private(Duration::from_secs(5), base.as_str())
                .unwrap();
        let hits = backend.search("rust lang", &[], &[]).unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        let request = requests.recv().unwrap();
        let lower = request.to_ascii_lowercase();
        for expected in [
            "user-agent: mozilla/5.0 (macintosh; intel mac os x 10_15_7)",
            "accept: text/html,application/xhtml+xml,application/xml;q=0.9",
            "accept-language: en-us,en;q=0.9",
            "cache-control: no-cache",
            "pragma: no-cache",
            "sec-ch-ua: \"microsoft edge\";v=\"131\", \"chromium\";v=\"131\", \"not_a brand\";v=\"24\"",
            "sec-ch-ua-mobile: ?0",
            "sec-ch-ua-platform: \"macos\"",
            "sec-fetch-dest: document",
            "sec-fetch-mode: navigate",
            "sec-fetch-site: none",
            "sec-fetch-user: ?1",
            "upgrade-insecure-requests: 1",
        ] {
            assert!(
                lower.contains(expected),
                "missing {expected:?} in:\n{request}"
            );
        }
        // Identity is requested because this build's reqwest has no
        // gzip/brotli features; the server must not compress the body.
        assert!(
            lower.contains("accept-encoding: identity"),
            "missing identity Accept-Encoding in:\n{request}"
        );
        // The query reaches Bing percent-encoded, as `encodeURIComponent` did.
        assert!(
            request.starts_with("GET /search?q=rust%20lang&setmkt=en-US "),
            "{request}"
        );
        handle.join().unwrap();
    }

    #[test]
    fn same_origin_redirects_are_followed() {
        let html = r#"<li class="b_algo"><h2><a href="https://example.com/r">R</a></h2></li>"#;
        let responses = vec![
            "HTTP/1.1 302 Found\r\nLocation: /results\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned(),
            http_response("200 OK", "Content-Type: text/html\r\n", html),
        ];
        let (base, handle) = serve_scripted(responses);
        let backend =
            BingBackend::with_base_url_allowing_private(Duration::from_secs(5), base).unwrap();
        let hits = backend.search("redirect", &[], &[]).unwrap();
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0].url, "https://example.com/r");
        handle.join().unwrap();
    }

    #[test]
    fn non_success_statuses_and_binary_bodies_are_rejected() {
        let (base, handle) = serve_scripted(vec![http_response(
            "503 Service Unavailable",
            "Content-Type: text/html\r\n",
            "<html>down</html>",
        )]);
        let backend =
            BingBackend::with_base_url_allowing_private(Duration::from_secs(5), base).unwrap();
        let error = backend.search("q1", &[], &[]).unwrap_err();
        assert!(error.to_string().contains("HTTP 503"), "{error}");
        handle.join().unwrap();

        let (base, handle) = serve_scripted(vec![http_response(
            "200 OK",
            "Content-Type: application/pdf\r\n",
            "%PDF",
        )]);
        let backend =
            BingBackend::with_base_url_allowing_private(Duration::from_secs(5), base).unwrap();
        let error = backend.search("q1", &[], &[]).unwrap_err();
        assert!(error.to_string().contains("non-text"), "{error}");
        handle.join().unwrap();
    }

    #[test]
    fn compressed_and_oversized_responses_are_rejected() {
        let (base, handle) = serve_scripted(vec![http_response(
            "200 OK",
            "Content-Type: text/html\r\nContent-Encoding: gzip\r\n",
            "<html></html>",
        )]);
        let backend =
            BingBackend::with_base_url_allowing_private(Duration::from_secs(5), base).unwrap();
        let error = backend.search("q1", &[], &[]).unwrap_err();
        assert!(error.to_string().contains("content encoding"), "{error}");
        handle.join().unwrap();

        let oversized: &'static str = Box::leak("x".repeat(MAX_SEARCH_BYTES + 1).into_boxed_str());
        let (base, handle) = serve_scripted(vec![http_response(
            "200 OK",
            "Content-Type: text/html\r\n",
            oversized,
        )]);
        let backend =
            BingBackend::with_base_url_allowing_private(Duration::from_secs(5), base).unwrap();
        let error = backend.search("q1", &[], &[]).unwrap_err();
        assert!(error.to_string().contains("too large"), "{error}");
        handle.join().unwrap();
    }

    #[test]
    fn strip_tags_keeps_literal_less_than_text() {
        assert_eq!(strip_tags("1 < 2 and <b>3</b> > 0"), "1 < 2 and 3 > 0");
        assert_eq!(strip_tags("<p>a\n  b</p>"), "a b");
    }

    #[test]
    fn oversized_queries_and_malformed_domains_are_rejected() {
        let query = "a".repeat(MAX_QUERY_BYTES + 1);
        assert!(parse_input(&json!({"query": query})).is_err());
        assert!(
            parse_input(&json!({"query": "ok", "allowed_domains": ["https://x.com"]})).is_err()
        );
        assert!(parse_input(&json!({"query": "ok", "blocked_domains": ["a b.com"]})).is_err());
    }
}
