//! Links in Manager messages that may open outside Okilum.

/// An http(s) URL the system browser may open; anything else is refused.
pub fn external_url(raw: &str) -> Option<url::Url> {
    url::Url::parse(raw)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use ::core::prelude::v1::test;

    #[test]
    fn only_web_links_leave_okilum() {
        for raw in ["https://example.com/a?b=c", "http://example.com/"] {
            assert_eq!(external_url(raw).unwrap().as_str(), raw);
        }
        for raw in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "okilum://x",
            "nonsense",
        ] {
            assert_eq!(external_url(raw), None, "{raw}");
        }
    }
}
