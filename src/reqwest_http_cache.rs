use crate::http::HttpOptions;
use crate::HrefStringResolver;

/// A resolver that uses reqwest with HTTP cache middleware to fetch images.
///
/// This resolver wraps a [`reqwest_middleware::ClientWithMiddleware`] configured
/// with [`http_cache_reqwest`] to cache HTTP responses according to standard
/// HTTP caching semantics.
///
/// Like [`ReqwestResolver`](`crate::reqwest::ReqwestResolver`), this resolver
/// must be used inside a multi-threaded [`tokio`] runtime and blocks the
/// current thread when resolving images. Outside a runtime, or inside a
/// `current_thread` runtime, it logs a warning and resolves nothing.
///
/// Fetches are limited by [`HttpOptions`]. Redirects are followed by the
/// resolver (so every hop is checked and cached separately) when the
/// underlying client does not follow them itself, as is the case for clients
/// built with [`client_builder`](crate::http::client_builder) and the
/// [`from_cache_options`](Self::from_cache_options) constructor.
#[derive(Debug, Clone)]
pub struct HttpCacheReqwestResolver {
    client: reqwest_middleware::ClientWithMiddleware,
    options: HttpOptions,
}

impl HttpCacheReqwestResolver {
    /// Create a new `HttpCacheReqwestResolver` with the given middleware client
    /// and the default [`HttpOptions`].
    pub fn new(client: reqwest_middleware::ClientWithMiddleware) -> Self {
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
                async move {
                    request.send().await.map_err(|e| match e {
                        reqwest_middleware::Error::Reqwest(e) => crate::http::display_error(e),
                        e => e.to_string(),
                    })
                }
            },
        ))?
    }

    /// Create a new `HttpCacheReqwestResolver` from cache configuration.
    ///
    /// This builds a [`reqwest::Client`] from [`client_builder`](crate::http::client_builder)
    /// with the given cache manager, mode, and options.
    /// Use [`new`](`Self::new`) if you need to customize the reqwest client or add other middleware.
    pub fn from_cache_options(
        manager: impl http_cache_reqwest::CacheManager + 'static,
        mode: http_cache_reqwest::CacheMode,
        options: http_cache_reqwest::HttpCacheOptions,
    ) -> Self {
        Self::from_cache_options_with_client(crate::http::default_client(), manager, mode, options)
    }

    /// Create a new `HttpCacheReqwestResolver` from a custom [`reqwest::Client`] and cache configuration.
    ///
    /// Use this if you need to customize the reqwest client (e.g., set timeouts, headers, TLS settings).
    pub fn from_cache_options_with_client(
        client: reqwest::Client,
        manager: impl http_cache_reqwest::CacheManager + 'static,
        mode: http_cache_reqwest::CacheMode,
        options: http_cache_reqwest::HttpCacheOptions,
    ) -> Self {
        let client = reqwest_middleware::ClientBuilder::new(client)
            .with(http_cache_reqwest::Cache(http_cache_reqwest::HttpCache {
                mode,
                manager,
                options,
            }))
            .build();
        Self::new(client)
    }

    /// Get the underlying [`ClientWithMiddleware`](`reqwest_middleware::ClientWithMiddleware`) of this resolver.
    pub fn client(&self) -> &reqwest_middleware::ClientWithMiddleware {
        &self.client
    }
}

impl From<reqwest_middleware::ClientWithMiddleware> for HttpCacheReqwestResolver {
    fn from(client: reqwest_middleware::ClientWithMiddleware) -> Self {
        Self::new(client)
    }
}

impl crate::HrefFetcher for HttpCacheReqwestResolver {
    fn fetch(&self, href: &str) -> Option<crate::FetchedResource> {
        let url = crate::http::parse_target(href)?;
        self.fetch_url(url).map(|f| f.resource)
    }
}

impl HrefStringResolver<'_> for HttpCacheReqwestResolver {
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
    use http_cache_reqwest::{Cache, CacheMode, HttpCache, HttpCacheOptions};
    use usvg::Options;

    fn build_cached_client(
        cache: impl http_cache_reqwest::CacheManager + 'static,
    ) -> reqwest_middleware::ClientWithMiddleware {
        reqwest_middleware::ClientBuilder::new(reqwest::Client::new())
            .with(Cache(HttpCache {
                mode: CacheMode::Default,
                manager: cache,
                options: HttpCacheOptions::default(),
            }))
            .build()
    }

    #[cfg(feature = "reqwest_http_cache_manager_moka")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn http_cache_moka_resolver() {
        let client = build_cached_client(http_cache_reqwest::MokaManager::default());
        let resolver = HttpCacheReqwestResolver::new(client);
        let mut options = Options::default();
        options.image_href_resolver.resolve_string = resolver.into_fn();

        let mut s = mockito::Server::new_async().await;
        let mock = s
            .mock("GET", "/gray.png")
            .with_status(200)
            .with_header("content-type", "image/png")
            .with_header("cache-control", "max-age=3600")
            .with_body(include_bytes!("../test_data/gray.png"))
            .expect_at_most(1)
            .create();

        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg">
                <image href="{}/gray.png" />
            </svg>"#,
            s.url()
        );

        // First request - should hit the server
        let tree = usvg::Tree::from_str(&svg, &options).unwrap();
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

        // Second request - should be served from cache (mock expects at most 1 hit)
        let tree = usvg::Tree::from_str(&svg, &options).unwrap();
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

        mock.assert();
    }
}
