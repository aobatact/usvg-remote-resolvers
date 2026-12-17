use std::sync::Arc;

macro_rules! log_warn {
    ($($arg:tt)*) => {
        #[cfg(feature = "log")]
        log::warn!($($arg)*);
        #[cfg(not(feature = "log"))]
        { let _ = format_args!($($arg)*); }
    };
}
pub(crate) use log_warn;

/// Displays an `href` without its user info and query, so that credentials
/// and signed-URL tokens do not end up in logs.
///
/// Works on the raw string, since the `href` may not be a valid URL (and the
/// `url` crate is optional). The output format matches
/// `url_util::Redacted`: the query is replaced with `?<redacted>` and the
/// fragment is dropped along with it.
pub(crate) struct RedactedHref<'a>(pub(crate) &'a str);

impl std::fmt::Display for RedactedHref<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let href = self.0;
        let (rest, query) = match href.split_once('?') {
            // A `?` after `#` belongs to the fragment, not a query.
            Some((before, _)) if !before.contains('#') => (before, true),
            _ => (href, false),
        };
        match rest.split_once("://") {
            Some((scheme, after)) => {
                let authority_end = after.find(['/', '#']).unwrap_or(after.len());
                let (authority, path) = after.split_at(authority_end);
                let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
                write!(f, "{scheme}://{host}{path}")?;
            }
            None => f.write_str(rest)?,
        }
        if query {
            f.write_str("?<redacted>")?;
        }
        Ok(())
    }
}

#[cfg(any(feature = "reqwest", feature = "reqwest_http_cache", feature = "s3"))]
/// Run `future` to completion from synchronous code inside a
/// multi-threaded tokio runtime.
///
/// Returns `None` (with a warning) instead of panicking when there is no
/// runtime or the runtime is not multi-threaded, since
/// [`tokio::task::block_in_place`] is only allowed there.
pub(crate) fn block_on<F: std::future::Future>(future: F) -> Option<F::Output> {
    let Ok(handle) = tokio::runtime::Handle::try_current() else {
        crate::utils::log_warn!("no tokio runtime found; cannot fetch remote resources");
        return None;
    };
    if handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread {
        crate::utils::log_warn!(
            "cannot fetch remote resources from a {:?} tokio runtime; \
             use a multi-threaded runtime",
            handle.runtime_flavor()
        );
        return None;
    }
    Some(tokio::task::block_in_place(|| handle.block_on(future)))
}

/// Read the `Content-Type` header as an owned string.
#[cfg(any(
    feature = "reqwest",
    feature = "reqwest_blocking",
    feature = "reqwest_http_cache"
))]
pub(crate) fn content_type_of(headers: &reqwest::header::HeaderMap) -> Option<String> {
    headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

/// Represents the image format types supported by usvg.
pub enum ImageKindTypes {
    /// JPEG image format.
    Jpeg,
    /// PNG image format.
    Png,
    /// GIF image format.
    Gif,
    /// WebP image format.
    Webp,
    /// SVG image format (parsed into a [`usvg::Tree`]).
    Svg,
}

impl ImageKindTypes {
    /// Detect the image type from the HTTP `Content-Type` header or the file extension in the `href`.
    ///
    /// The `content_type` is checked first. If it is `None` or not recognized,
    /// the file extension of the `href` is used as a fallback.
    pub fn get_image_type(content_type: Option<&str>, href: &str) -> Option<Self> {
        content_type
            .and_then(Self::from_content_type)
            .or_else(|| Self::from_extension(href))
    }

    /// Detect the image type from a `Content-Type` value, ignoring parameters
    /// (e.g. `; charset=utf-8`) and case.
    fn from_content_type(content_type: &str) -> Option<Self> {
        let essence = content_type.split(';').next().unwrap_or_default().trim();
        let kind = if essence.eq_ignore_ascii_case("image/png") {
            Self::Png
        } else if essence.eq_ignore_ascii_case("image/jpeg") {
            Self::Jpeg
        } else if essence.eq_ignore_ascii_case("image/webp") {
            Self::Webp
        } else if essence.eq_ignore_ascii_case("image/gif") {
            Self::Gif
        } else if essence.eq_ignore_ascii_case("image/svg+xml") {
            Self::Svg
        } else {
            return None;
        };
        Some(kind)
    }

    /// Detect the image type from the file extension of the last path segment
    /// of `href`, ignoring any query or fragment and case.
    fn from_extension(href: &str) -> Option<Self> {
        let path = href.split(['?', '#']).next().unwrap_or_default();
        let file_name = path.rsplit('/').next().unwrap_or_default();
        let ext = file_name.rsplit_once('.')?.1.to_ascii_lowercase();
        let kind = match ext.as_str() {
            "png" => Self::Png,
            "jpg" | "jpeg" => Self::Jpeg,
            "webp" => Self::Webp,
            "gif" => Self::Gif,
            "svg" => Self::Svg,
            _ => return None,
        };
        Some(kind)
    }

    /// Convert image data into a [`usvg::ImageKind`] based on this image type.
    ///
    /// For SVG images, the data is parsed into a [`usvg::Tree`] the same way
    /// usvg parses nested SVG images ([`usvg::Tree::from_data_nested`]):
    /// external images referenced by the nested SVG are not loaded and
    /// `resources_dir` is cleared, so that a fetched SVG cannot make the
    /// resolver fetch further resources (or itself, recursively).
    /// Returns `None` if the SVG parsing fails.
    pub fn into_image_kind(
        self,
        vec: Arc<Vec<u8>>,
        options: &usvg::Options,
    ) -> Option<usvg::ImageKind> {
        let ik = match self {
            Self::Jpeg => usvg::ImageKind::JPEG(vec),
            Self::Png => usvg::ImageKind::PNG(vec),
            Self::Gif => usvg::ImageKind::GIF(vec),
            Self::Webp => usvg::ImageKind::WEBP(vec),
            Self::Svg => {
                let tree = usvg::Tree::from_data_nested(&vec, options).ok()?;
                usvg::ImageKind::SVG(tree)
            }
        };
        Some(ik)
    }
}

#[cfg(test)]
mod tests {
    use super::ImageKindTypes as T;

    fn kind(ct: Option<&str>, href: &str) -> Option<&'static str> {
        T::get_image_type(ct, href).map(|k| match k {
            T::Png => "png",
            T::Jpeg => "jpeg",
            T::Gif => "gif",
            T::Webp => "webp",
            T::Svg => "svg",
        })
    }

    #[test]
    fn content_type_ignores_parameters_and_case() {
        assert_eq!(kind(Some("image/svg+xml; charset=utf-8"), "x"), Some("svg"));
        assert_eq!(kind(Some("Image/PNG"), "x"), Some("png"));
        assert_eq!(kind(Some(" image/jpeg ;q=1"), "x"), Some("jpeg"));
    }

    #[test]
    fn extension_fallback() {
        assert_eq!(kind(None, "https://cdn/x.svg?v=2"), Some("svg"));
        assert_eq!(kind(None, "https://cdn/x.PNG#frag"), Some("png"));
        assert_eq!(
            kind(Some("application/octet-stream"), "/a/b.jpg"),
            Some("jpeg")
        );
        assert_eq!(kind(None, "https://example.com"), None);
        assert_eq!(kind(None, "https://cdn.example/a.b/file"), None);
        assert_eq!(kind(None, "https://cdn/x?name=y.png"), None);
    }

    #[test]
    fn redacted_href() {
        use super::RedactedHref as R;
        let r = |href| R(href).to_string();
        assert_eq!(r("https://host/a.png"), "https://host/a.png");
        assert_eq!(r("https://user:pw@host/a.png"), "https://host/a.png");
        assert_eq!(r("https://u@h@host/a.png#f"), "https://host/a.png#f");
        assert_eq!(
            r("https://bucket/x.png?X-Amz-Signature=abc#frag"),
            "https://bucket/x.png?<redacted>"
        );
        assert_eq!(r("https://user:pw@host?t=1"), "https://host?<redacted>");
        assert_eq!(
            r("s3://bucket/key?versionId=1"),
            "s3://bucket/key?<redacted>"
        );
        assert_eq!(r("./images/a.png"), "./images/a.png");
        assert_eq!(r("a.png#x?y"), "a.png#x?y");
        assert_eq!(r("not a url @ all"), "not a url @ all");
    }
}
