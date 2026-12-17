use crate::http::HttpOptions;
use crate::HrefStringResolver;

/// A resolver that uses reqwest to fetch images.
///
/// This resolver must be used inside a multi-threaded [`tokio`] runtime and
/// blocks the current thread (via [`tokio::task::block_in_place`]) while
/// resolving images. Outside a runtime, or inside a `current_thread` runtime,
/// it logs a warning and resolves nothing instead of panicking.
///
/// Fetches are limited by [`HttpOptions`] (body size, timeout, redirects and
/// an optional URL filter). The [`Default`] resolver uses a client built with
/// [`client_builder`](crate::http::client_builder), which leaves redirects to
/// the resolver so that every hop is checked; see [`HttpOptions`] for what is
/// checked when a custom client follows redirects itself.
#[derive(Debug, Clone)]
pub struct ReqwestResolver {
    client: reqwest::Client,
    options: HttpOptions,
}

impl Default for ReqwestResolver {
    fn default() -> Self {
        Self::new(crate::http::default_client())
    }
}

impl ReqwestResolver {
    /// Create a new `ReqwestResolver` with the given [`Client`](`reqwest::Client`)
    /// and the default [`HttpOptions`].
    pub fn new(client: reqwest::Client) -> Self {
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

    /// Get the underlying [`Client`](`reqwest::Client`) of this resolver.
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    /// Get the [`HttpOptions`] applied to each fetch.
    pub fn options(&self) -> &HttpOptions {
        &self.options
    }

    fn fetch_url(&self, url: url::Url) -> Option<crate::http::Fetched> {
        crate::utils::block_on(crate::http::fetch(
            &self.options,
            url,
            |url, timeout, headers| {
                let mut request = self.client.get(url).headers(headers);
                if let Some(timeout) = timeout {
                    request = request.timeout(timeout);
                }
                async move { request.send().await.map_err(crate::http::display_error) }
            },
        ))?
    }
}

impl From<reqwest::Client> for ReqwestResolver {
    fn from(client: reqwest::Client) -> Self {
        Self::new(client)
    }
}

impl crate::HrefFetcher for ReqwestResolver {
    fn fetch(&self, href: &str) -> Option<crate::FetchedResource> {
        let url = crate::http::parse_target(href)?;
        self.fetch_url(url).map(|f| f.resource)
    }
}

impl HrefStringResolver<'_> for ReqwestResolver {
    fn is_target(&self, href: &str) -> bool {
        crate::http::is_target(href)
    }
    fn get_image_kind(&self, href: &str, options: &usvg::Options) -> Option<usvg::ImageKind> {
        let url = crate::http::parse_target(href)?;
        self.fetch_url(url)?.into_image_kind(options)
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use usvg::Options;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reqwest_resolver() {
        let resolver = ReqwestResolver::default();
        let mut options = Options::default();
        options.image_href_resolver.resolve_string = resolver.into_fn();

        let mut s = mockito::Server::new_async().await;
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

    #[tokio::test]
    async fn current_thread_runtime_does_not_panic() {
        use crate::HrefFetcher;
        let mut s = mockito::Server::new_async().await;
        let mock = s
            .mock("GET", "/gray.png")
            .with_status(200)
            .with_header("content-type", "image/png")
            .with_body(include_bytes!("../test_data/gray.png"))
            .expect(0)
            .create_async()
            .await;

        let resolver = ReqwestResolver::default();
        assert!(resolver.fetch(&format!("{}/gray.png", s.url())).is_none());
        mock.assert_async().await;
    }

    #[test]
    fn no_runtime_does_not_panic() {
        use crate::HrefFetcher;
        let resolver = ReqwestResolver::default();
        assert!(resolver.fetch("http://127.0.0.1:9/gray.png").is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn body_size_limit() {
        use crate::HrefFetcher;
        let mut s = mockito::Server::new_async().await;
        s.mock("GET", "/fixed")
            .with_status(200)
            .with_body(vec![0u8; 100])
            .create_async()
            .await;
        s.mock("GET", "/chunked")
            .with_status(200)
            .with_chunked_body(|w| {
                for _ in 0..10 {
                    w.write_all(&[0u8; 10])?;
                }
                Ok(())
            })
            .create_async()
            .await;

        let resolver = ReqwestResolver::default();
        let limited = resolver
            .clone()
            .with_options(HttpOptions::new().with_max_body_size(99));
        for path in ["/fixed", "/chunked"] {
            let url = format!("{}{}", s.url(), path);
            assert_eq!(resolver.fetch(&url).unwrap().body.len(), 100, "{path}");
            assert!(limited.fetch(&url).is_none(), "{path}");
        }
        let exact = resolver.with_options(HttpOptions::new().with_max_body_size(100));
        assert!(exact.fetch(&format!("{}/chunked", s.url())).is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn follows_redirects_and_detects_type_from_final_url() {
        let mut s = mockito::Server::new_async().await;
        s.mock("GET", "/short")
            .with_status(302)
            .with_header("location", "/img/gray.png?sig=secret")
            .create_async()
            .await;
        s.mock("GET", "/img/gray.png")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "application/octet-stream")
            .with_body(include_bytes!("../test_data/gray.png"))
            .create_async()
            .await;

        let resolver = ReqwestResolver::default();
        let options = Options::default();
        let href = format!("{}/short", s.url());
        assert!(resolver.is_target(&href));
        assert!(matches!(
            resolver.get_image_kind(&href, &options),
            Some(usvg::ImageKind::PNG(_))
        ));

        let no_redirects =
            ReqwestResolver::default().with_options(HttpOptions::new().with_max_redirects(0));
        assert!(no_redirects.get_image_kind(&href, &options).is_none());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn sensitive_headers_are_not_sent_across_origins() {
        use crate::HrefFetcher;
        use mockito::Matcher;
        use reqwest::header::{HeaderValue, AUTHORIZATION};

        let mut origin = mockito::Server::new_async().await;
        let mut other = mockito::Server::new_async().await;
        let cross = origin
            .mock("GET", "/cross")
            .match_header("authorization", "Bearer T")
            .with_status(302)
            .with_header("location", &format!("{}/b.png", other.url()))
            .expect(1)
            .create();
        let b = other
            .mock("GET", "/b.png")
            .match_header("authorization", Matcher::Missing)
            .with_status(200)
            .with_body(b"b")
            .expect(1)
            .create();

        let resolver = ReqwestResolver::default().with_options(
            HttpOptions::new()
                .with_sensitive_header(AUTHORIZATION, HeaderValue::from_static("Bearer T")),
        );
        assert!(resolver.fetch(&format!("{}/cross", origin.url())).is_some());
        cross.assert();
        b.assert();
    }
}
