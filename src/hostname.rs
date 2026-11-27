//! Hostname helpers: the one place that turns URLs into hosts, apex domains
//! and short display names.

/// The host part of `url` (e.g. `hnrss.org`), or `None` if `url` doesn't parse.
pub fn host(url: &str) -> Option<String> {
    url::Url::parse(url).ok()?.host_str().map(str::to_owned)
}

/// Prefix for user-facing log lines: the URL's host, or the raw URL if it has none.
pub fn log_prefix(url: &str) -> String {
    host(url).unwrap_or_else(|| url.to_owned())
}

/// Second-to-last host label as a short display title.
/// "https://www.inoreader.com/..." → "inoreader"; unparseable → "feed".
pub fn domain_title(url: &str) -> String {
    let Some(host) = host(url) else {
        return "feed".to_string();
    };
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() >= 2 {
        parts[parts.len() - 2].to_string()
    } else {
        host
    }
}

/// Reduces a hostname to its registrable domain (apex).
/// "feeds.arstechnica.com" → "arstechnica.com"
/// "www.bbc.co.uk"         → "bbc.co.uk"
/// "example.com"           → "example.com"
pub fn apex(host: &str) -> &str {
    const MULTI_PART_TLDS: &[&str] = &[
        ".co.uk", ".co.jp", ".co.kr", ".co.nz", ".co.za",
        ".com.au", ".com.br", ".com.cn", ".com.mx", ".com.tw",
        ".org.uk", ".net.au", ".ac.uk", ".gov.uk",
    ];

    // Handle multi-part TLDs first
    for suffix in MULTI_PART_TLDS {
        if let Some(prefix) = host.strip_suffix(suffix) {
            // Find the last dot in the prefix to get the registrable part
            return match prefix.rfind('.') {
                Some(idx) => &host[idx + 1..],
                None => host, // host is already "something.co.uk" with no subdomain
            };
        }
    }

    // Standard case: take the last two dot-separated segments
    let dot_count = host.matches('.').count();
    if dot_count <= 1 {
        return host; // already apex (e.g. "example.com") or weird (e.g. "localhost")
    }
    let pos = host.match_indices('.').nth(dot_count - 2).unwrap().0;
    &host[pos + 1..]
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── host / log_prefix ─────────────────────────────────────────────────────

    #[test]
    fn host_parses_url() {
        assert_eq!(host("https://hnrss.org/newest?points=100").as_deref(), Some("hnrss.org"));
    }

    #[test]
    fn host_invalid_url_is_none() {
        assert_eq!(host("not-a-url"), None);
    }

    #[test]
    fn log_prefix_falls_back_to_raw_url() {
        assert_eq!(log_prefix("https://example.com/feed"), "example.com");
        assert_eq!(log_prefix("not-a-url"), "not-a-url");
    }

    // ── domain_title ──────────────────────────────────────────────────────────

    #[test]
    fn domain_title_www_prefix() {
        assert_eq!(domain_title("https://www.example.com/"), "example");
    }

    #[test]
    fn domain_title_subdomain() {
        assert_eq!(domain_title("https://news.ycombinator.com/"), "ycombinator");
    }

    #[test]
    fn domain_title_bare_domain() {
        assert_eq!(domain_title("https://example.com/some/path"), "example");
    }

    #[test]
    fn domain_title_invalid_url_returns_feed() {
        assert_eq!(domain_title("not-a-url"), "feed");
    }

    // ── apex ──────────────────────────────────────────────────────────────────

    #[test]
    fn apex_strips_www() {
        assert_eq!(apex("www.example.com"), "example.com");
    }

    #[test]
    fn apex_multi_part_tld_co_uk() {
        assert_eq!(apex("www.bbc.co.uk"), "bbc.co.uk");
    }

    #[test]
    fn apex_already_apex() {
        assert_eq!(apex("example.com"), "example.com");
    }
}
