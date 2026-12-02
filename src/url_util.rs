//! URL helpers shared by the HTTP resolvers.

use std::fmt;

use url::Url;

/// Parse `href` as an absolute `http`/`https` URL, without the fragment.
///
/// The scheme is matched case-insensitively (`HTTPS://...` is accepted).
/// This is the single place the scheme of a requested URL is checked; redirect
/// targets are checked by [`resolve_redirect`] with the same helper.
pub(crate) fn parse_http_url(href: &str) -> Option<Url> {
    let mut url = Url::parse(href).ok()?;
    if !is_http(&url) {
        return None;
    }
    url.set_fragment(None);
    Some(url)
}

fn is_http(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
}

/// Resolve a `Location` header value against the URL of the request that
/// produced it. Only `http`/`https` targets are accepted; the fragment is dropped.
pub(crate) fn resolve_redirect(base: &Url, location: &str) -> Option<Url> {
    let location = location.trim();
    if location.is_empty() {
        return None;
    }
    let mut next = base.join(location).ok()?;
    if !is_http(&next) {
        return None;
    }
    next.set_fragment(None);
    Some(next)
}

/// Whether moving from `from` to `to` downgrades `https` to `http`.
pub(crate) fn is_downgrade(from: &Url, to: &Url) -> bool {
    from.scheme() == "https" && to.scheme() == "http"
}

/// Displays a URL with its user info and query removed, so that credentials
/// and signed-URL tokens do not end up in logs.
pub(crate) struct Redacted<'a>(pub(crate) &'a Url);

impl fmt::Display for Redacted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let url = self.0;
        if url.username().is_empty() && url.password().is_none() && url.query().is_none() {
            return f.write_str(url.as_str());
        }
        let mut url = url.clone();
        // Only fails for URLs that cannot have user info, which have none.
        let _ = url.set_username("");
        let _ = url.set_password(None);
        let had_query = url.query().is_some();
        url.set_query(None);
        f.write_str(url.as_str())?;
        if had_query {
            f.write_str("?<redacted>")?;
        }
        Ok(())
    }
}

/// Convert a fetched resource into an image, detecting its type from the
/// content type and the extension of the URL that served it.
///
/// The final URL after redirects is preferred, but `requested` is used as a
/// fallback when the final URL has no recognizable extension (e.g. a signed
/// storage URL).
pub(crate) fn fetched_into_image_kind(
    fetched: crate::FetchedResource,
    requested: &Url,
    final_url: &Url,
    options: &usvg::Options,
) -> Option<usvg::ImageKind> {
    let content_type = fetched.content_type.as_deref();
    let detected =
        |url: &Url| crate::utils::ImageKindTypes::get_image_type(content_type, url.path());
    let source = if detected(final_url).is_some() {
        final_url
    } else {
        requested
    };
    crate::fetched_into_image_kind(&Redacted(source).to_string(), fetched, options)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn r(base: &str, loc: &str) -> String {
        resolve_redirect(&Url::parse(base).unwrap(), loc)
            .unwrap()
            .to_string()
    }

    #[test]
    fn resolve_absolute() {
        assert_eq!(
            r("http://a.example/x/y.png", "https://b.example/z.png"),
            "https://b.example/z.png"
        );
    }

    #[test]
    fn resolve_scheme_relative() {
        assert_eq!(
            r("https://a.example/x/y.png", "//b.example/z.png"),
            "https://b.example/z.png"
        );
    }

    #[test]
    fn resolve_absolute_path() {
        assert_eq!(
            r("https://a.example/x/y.png?q=1", "/z.png"),
            "https://a.example/z.png"
        );
    }

    #[test]
    fn resolve_relative_path() {
        assert_eq!(
            r("https://a.example/x/y.png", "z.png"),
            "https://a.example/x/z.png"
        );
        assert_eq!(r("https://a.example", "z.png"), "https://a.example/z.png");
        assert_eq!(
            r("https://a.example/x/y/z.png", "../w.png"),
            "https://a.example/x/w.png"
        );
    }

    #[test]
    fn resolve_query_only() {
        assert_eq!(
            r("https://a.example/x/y.png?a=1", "?b=2"),
            "https://a.example/x/y.png?b=2"
        );
    }

    #[test]
    fn resolve_fragment_only_keeps_resource() {
        assert_eq!(
            r("https://a.example/x/y.png", "#top"),
            "https://a.example/x/y.png"
        );
    }

    #[test]
    fn resolve_drops_fragment() {
        assert_eq!(
            r("https://a.example/x/y.png", "/z.png#frag"),
            "https://a.example/z.png"
        );
    }

    #[test]
    fn resolve_encodes_location() {
        assert_eq!(
            r("https://a.example/x/y.png", "/画像 1.png"),
            "https://a.example/%E7%94%BB%E5%83%8F%201.png"
        );
    }

    #[test]
    fn resolve_rejects_non_http() {
        let base = Url::parse("https://a.example/").unwrap();
        assert!(resolve_redirect(&base, " ").is_none());
        assert!(resolve_redirect(&base, "file:///etc/passwd").is_none());
        assert!(resolve_redirect(&base, "data:image/png;base64,AAAA").is_none());
    }

    #[test]
    fn parse_accepts_http_case_insensitively() {
        assert_eq!(
            parse_http_url("HTTPS://A.example/x.png#f")
                .unwrap()
                .as_str(),
            "https://a.example/x.png"
        );
        assert!(parse_http_url("Http://a.example/x.png").is_some());
        assert!(parse_http_url("file:///etc/passwd").is_none());
        assert!(parse_http_url("data:image/png;base64,AAAA").is_none());
        assert!(parse_http_url("relative/x.png").is_none());
    }

    #[test]
    fn downgrade() {
        let u = |s: &str| Url::parse(s).unwrap();
        assert!(is_downgrade(&u("https://a/"), &u("http://a/")));
        assert!(!is_downgrade(&u("http://a/"), &u("https://a/")));
        assert!(!is_downgrade(&u("https://a/"), &u("https://b/")));
        assert!(!is_downgrade(&u("http://a/"), &u("http://b/")));
    }

    #[test]
    fn redacted_hides_userinfo_and_query() {
        let s = |u: &str| Redacted(&Url::parse(u).unwrap()).to_string();
        assert_eq!(
            s("https://user:secret@a.example/x.png"),
            "https://a.example/x.png"
        );
        assert_eq!(s("https://a.example/x.png"), "https://a.example/x.png");
        assert_eq!(
            s("https://u@a.example/x.png?X-Amz-Signature=abc"),
            "https://a.example/x.png?<redacted>"
        );
    }
}
