use super::HrefStringResolver;
use crate::http::HttpOptions;

/// Blocking Reqwest resolver.
///
/// This resolver uses `reqwest::blocking::Client` to fetch images.
/// Cannot be used inside async context.
/// If you want to use it inside async context, use [`ReqwestResolver`](`crate::reqwest::ReqwestResolver`) instead.
///
/// Fetches are limited by [`HttpOptions`] (body size, timeout, redirects and
/// an optional URL filter). The [`Default`] resolver uses a client built with
/// [`blocking_client_builder`](crate::http::blocking_client_builder), which
/// leaves redirects to the resolver so that every hop is checked.
#[derive(Debug, Clone)]
pub struct BlockingReqwestResolver {
    client: reqwest::blocking::Client,
    options: HttpOptions,
}

impl Default for BlockingReqwestResolver {
    fn default() -> Self {
        Self::new(crate::http::default_blocking_client())
    }
}

impl BlockingReqwestResolver {
    /// Create a new `BlockingReqwestResolver` with the given [`Client`](`reqwest::blocking::Client`)
    /// and the default [`HttpOptions`].
    pub fn new(client: reqwest::blocking::Client) -> Self {
        Self {
            client,
            options: HttpOptions::default(),
        }
    }

    /// Replace the [`HttpOptions`] applied to each fetch.
    pub fn with_options(mut self, options: HttpOptions) -> Self {
        self.options = options;
        self
    }

    /// Get the underlying [`Client`](`reqwest::blocking::Client`) of this resolver.
    pub fn client(&self) -> &reqwest::blocking::Client {
        &self.client
    }

    /// Get the [`HttpOptions`] applied to each fetch.
    pub fn options(&self) -> &HttpOptions {
        &self.options
    }
}

impl From<reqwest::blocking::Client> for BlockingReqwestResolver {
    fn from(client: reqwest::blocking::Client) -> Self {
        Self::new(client)
    }
}

impl crate::HrefFetcher for BlockingReqwestResolver {
    fn fetch(&self, href: &str) -> Option<crate::FetchedResource> {
        let url = crate::http::parse_target(href)?;
        crate::http::fetch_blocking(&self.options, &self.client, url).map(|f| f.resource)
    }
}

impl HrefStringResolver<'_> for BlockingReqwestResolver {
    fn is_target(&self, href: &str) -> bool {
        crate::http::is_target(href)
    }
    fn get_image_kind(&self, href: &str, options: &usvg::Options) -> Option<usvg::ImageKind> {
        let url = crate::http::parse_target(href)?;
        crate::http::fetch_blocking(&self.options, &self.client, url)?.into_image_kind(options)
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use usvg::Options;

    #[test]
    fn reqwest_resolver() {
        let resolver = BlockingReqwestResolver::default();
        let mut options = Options::default();
        options.image_href_resolver.resolve_string = resolver.into_fn();

        let mut s = mockito::Server::new();
        s.mock("GET", "/gray.png")
            .with_status(200)
            .with_header("content-type", "image/png")
            .with_body(include_bytes!("../test_data/gray.png"))
            .create();

        let tree = usvg::Tree::from_str(
            &format!(
                r#"<svg xmlns="http://www.w3.org/2000/svg">
                <image href="{}/gray.png" />
            </svg>"#,
                s.url()
            ),
            &options,
        )
        .unwrap();

        let mut pixmap = resvg::tiny_skia::Pixmap::new(200, 200).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::identity(),
            &mut pixmap.as_mut(),
        );
        assert_eq!(
            pixmap.pixel(0, 0).unwrap(),
            resvg::tiny_skia::PremultipliedColorU8::from_rgba(127, 127, 127, 255).unwrap()
        );
        assert_eq!(
            pixmap.pixel(199, 0).unwrap(),
            resvg::tiny_skia::PremultipliedColorU8::from_rgba(255, 127, 0, 255).unwrap()
        );
        assert_eq!(
            pixmap.pixel(0, 199).unwrap(),
            resvg::tiny_skia::PremultipliedColorU8::from_rgba(255, 0, 127, 255).unwrap()
        );
        assert_eq!(
            pixmap.pixel(199, 199).unwrap(),
            resvg::tiny_skia::PremultipliedColorU8::from_rgba(0, 127, 255, 255).unwrap()
        );
    }

    #[test]
    fn fetch_bytes() {
        use crate::HrefFetcher;
        let mut s = mockito::Server::new();
        s.mock("GET", "/font.ttf")
            .with_status(200)
            .with_header("content-type", "font/ttf")
            .with_body(b"font-bytes")
            .create();
        s.mock("GET", "/missing.ttf")
            .with_status(404)
            .with_body("not found")
            .create();

        let resolver = BlockingReqwestResolver::default();
        let fetched = resolver.fetch(&format!("{}/font.ttf", s.url())).unwrap();
        assert_eq!(fetched.body.as_slice(), b"font-bytes");
        assert_eq!(fetched.content_type.as_deref(), Some("font/ttf"));
        // 非 2xx は失敗扱い (エラーページ本文を返さない)
        assert!(resolver
            .fetch(&format!("{}/missing.ttf", s.url()))
            .is_none());
        // 対象外のスキーム
        assert!(resolver.fetch("s3://bucket/key").is_none());
    }

    #[test]
    fn url_filter_applies_to_redirect_targets() {
        use crate::HrefFetcher;
        let mut s = mockito::Server::new();
        s.mock("GET", "/ok.png")
            .with_status(200)
            .with_body(b"ok")
            .create();
        s.mock("GET", "/to-blocked")
            .with_status(301)
            .with_header("location", "/blocked/secret")
            .create();
        let blocked = s
            .mock("GET", "/blocked/secret")
            .with_status(200)
            .with_body(b"secret")
            .expect(0)
            .create();

        let resolver = BlockingReqwestResolver::default().with_options(
            HttpOptions::new().with_url_filter(|url| !url.path().starts_with("/blocked")),
        );
        assert!(resolver.fetch(&format!("{}/ok.png", s.url())).is_some());
        assert!(resolver.fetch(&format!("{}/to-blocked", s.url())).is_none());
        assert!(resolver
            .fetch(&format!("{}/blocked/secret", s.url()))
            .is_none());
        blocked.assert();
    }

    #[test]
    fn too_many_redirects() {
        use crate::HrefFetcher;
        let mut s = mockito::Server::new();
        s.mock("GET", "/loop")
            .with_status(302)
            .with_header("location", "/loop")
            .expect(3)
            .create();
        let resolver = BlockingReqwestResolver::default()
            .with_options(HttpOptions::new().with_max_redirects(2));
        assert!(resolver.fetch(&format!("{}/loop", s.url())).is_none());
    }

    #[test]
    fn scheme_is_case_insensitive() {
        use crate::HrefFetcher;
        let mut s = mockito::Server::new();
        s.mock("GET", "/a.png")
            .with_status(200)
            .with_body(b"a")
            .create();
        let resolver = BlockingReqwestResolver::default();
        let href = format!("{}/a.png", s.url()).replacen("http://", "HTTP://", 1);
        assert!(resolver.is_target(&href));
        assert!(resolver.fetch(&href).is_some());
    }

    #[test]
    fn content_type_with_parameters() {
        let mut s = mockito::Server::new();
        s.mock("GET", "/img")
            .with_status(200)
            .with_header("content-type", "Image/PNG; charset=binary")
            .with_body(include_bytes!("../test_data/gray.png"))
            .create();
        let resolver = BlockingReqwestResolver::default();
        assert!(matches!(
            resolver.get_image_kind(&format!("{}/img", s.url()), &usvg::Options::default()),
            Some(usvg::ImageKind::PNG(_))
        ));
    }

    #[test]
    fn timeout() {
        use crate::HrefFetcher;
        let mut s = mockito::Server::new();
        s.mock("GET", "/slow")
            .with_status(200)
            .with_chunked_body(|w| {
                std::thread::sleep(std::time::Duration::from_secs(2));
                w.write_all(b"late")
            })
            .create();
        let resolver = BlockingReqwestResolver::default()
            .with_options(HttpOptions::new().with_timeout(std::time::Duration::from_millis(200)));
        let start = std::time::Instant::now();
        assert!(resolver.fetch(&format!("{}/slow", s.url())).is_none());
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }

    /// With a TLS feature enabled, an `https://` request opens a connection
    /// instead of failing because the scheme is unsupported.
    #[cfg(any(feature = "rustls-tls", feature = "native-tls"))]
    #[test]
    fn https_is_supported() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        // The handshake never completes; only the connection attempt matters.
        let _ = crate::http::default_blocking_client()
            .get(format!("https://127.0.0.1:{port}/"))
            .timeout(std::time::Duration::from_millis(500))
            .send();
        listener.set_nonblocking(true).unwrap();
        assert!(
            listener.accept().is_ok(),
            "no connection was made for an https URL"
        );
    }

    #[test]
    fn sensitive_headers_are_not_sent_across_origins() {
        use crate::HrefFetcher;
        use mockito::Matcher;
        use reqwest::header::{HeaderValue, AUTHORIZATION};

        let mut origin = mockito::Server::new();
        let mut other = mockito::Server::new();
        // Same-origin redirect keeps the header.
        let same = origin
            .mock("GET", "/same")
            .match_header("authorization", "Bearer T")
            .with_status(302)
            .with_header("location", "/a.png")
            .expect(1)
            .create();
        let a = origin
            .mock("GET", "/a.png")
            .match_header("authorization", "Bearer T")
            .with_status(200)
            .with_body(b"a")
            .expect(1)
            .create();
        // Cross-origin redirect drops it, also when redirected back.
        let cross = origin
            .mock("GET", "/cross")
            .match_header("authorization", "Bearer T")
            .with_status(302)
            .with_header("location", &format!("{}/b", other.url()))
            .expect(1)
            .create();
        let b = other
            .mock("GET", "/b")
            .match_header("authorization", Matcher::Missing)
            .with_status(302)
            .with_header("location", &format!("{}/back.png", origin.url()))
            .expect(1)
            .create();
        let back = origin
            .mock("GET", "/back.png")
            .match_header("authorization", Matcher::Missing)
            .with_status(200)
            .with_body(b"back")
            .expect(1)
            .create();

        let resolver = BlockingReqwestResolver::default().with_options(
            HttpOptions::new()
                .with_sensitive_header(AUTHORIZATION, HeaderValue::from_static("Bearer T")),
        );
        assert!(resolver.fetch(&format!("{}/same", origin.url())).is_some());
        assert!(resolver.fetch(&format!("{}/cross", origin.url())).is_some());
        for m in [same, a, cross, b, back] {
            m.assert();
        }
    }

    #[test]
    fn nested_svg_does_not_load_external_images() {
        let mut s = mockito::Server::new();
        let nested = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">
                <image href="{}/gray.png" width="10" height="10" />
            </svg>"#,
            s.url()
        );
        let svg_mock = s
            .mock("GET", "/nested.svg")
            .with_status(200)
            .with_header("content-type", "image/svg+xml")
            .with_body(nested)
            .expect(1)
            .create();
        let png_mock = s
            .mock("GET", "/gray.png")
            .with_status(200)
            .with_header("content-type", "image/png")
            .with_body(include_bytes!("../test_data/gray.png"))
            .expect(0)
            .create();

        let mut options = usvg::Options::default();
        BlockingReqwestResolver::default().set_into_options(&mut options);
        let kind = BlockingReqwestResolver::default()
            .get_image_kind(&format!("{}/nested.svg", s.url()), &options)
            .unwrap();
        let usvg::ImageKind::SVG(tree) = kind else {
            panic!("expected an SVG image");
        };
        // The nested SVG's own <image> is dropped, not fetched.
        assert!(!tree.root().has_children());
        svg_mock.assert();
        png_mock.assert();
    }
}
