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
///
/// # Body size limit
///
/// The cache middleware reads the whole response body into memory before it
/// returns the response. To enforce [`HttpOptions::max_body_size`] while the
/// body is read from the network, the client must have the [`BodySizeLimit`]
/// middleware attached *after* the cache middleware.
/// [`from_cache_options`](Self::from_cache_options) and
/// [`from_cache_options_with_client`](Self::from_cache_options_with_client)
/// do this; when you build the client yourself for [`new`](Self::new), add it
/// with `.with(BodySizeLimit)` after the cache. Without it the limit is still
/// checked, but only after the body has been buffered in full.
#[derive(Debug, Clone)]
pub struct HttpCacheReqwestResolver {
    client: reqwest_middleware::ClientWithMiddleware,
    options: HttpOptions,
}

impl HttpCacheReqwestResolver {
    /// Create a new `HttpCacheReqwestResolver` with the given middleware client
    /// and the default [`HttpOptions`].
    ///
    /// Attach [`BodySizeLimit`] after the cache middleware so that the body
    /// size limit applies before the body is buffered; see
    /// [Body size limit](Self#body-size-limit).
    ///
    /// ```
    /// # #[cfg(feature = "reqwest_http_cache_manager_moka")]
    /// # {
    /// use http_cache_reqwest::{Cache, CacheMode, HttpCache, HttpCacheOptions, MokaManager};
    /// use usvg_remote_resolvers::reqwest_http_cache::{BodySizeLimit, HttpCacheReqwestResolver};
    ///
    /// let client = reqwest_middleware::ClientBuilder::new(
    ///     usvg_remote_resolvers::http::client_builder().build().unwrap(),
    /// )
    /// .with(Cache(HttpCache {
    ///     mode: CacheMode::Default,
    ///     manager: MokaManager::default(),
    ///     options: HttpCacheOptions::default(),
    /// }))
    /// .with(BodySizeLimit)
    /// .build();
    /// let resolver = HttpCacheReqwestResolver::new(client);
    /// # }
    /// ```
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
                let mut request = self
                    .client
                    .get(url)
                    .headers(headers)
                    .with_extension(MaxBodySize(self.options.max_body_size()));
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
            .with(BodySizeLimit)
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

/// Request extension carrying [`HttpOptions::max_body_size`] to [`BodySizeLimit`].
#[derive(Debug, Clone, Copy)]
struct MaxBodySize(usize);

/// Upper bound on the buffer pre-allocated from a `Content-Length` header.
const MAX_PREALLOC_SIZE: usize = 1024 * 1024;

/// Middleware that enforces [`HttpOptions::max_body_size`] for
/// [`HttpCacheReqwestResolver`] while the body is read from the network.
///
/// Attach it *after* the cache middleware, so that it runs between the cache
/// and the network. It reads the response body up to the limit of the
/// resolver that sent the request and fails the request as soon as the limit
/// is exceeded, instead of letting the cache buffer an unbounded body.
/// Requests that were not sent by an [`HttpCacheReqwestResolver`] pass
/// through unchanged.
#[derive(Debug, Default, Clone, Copy)]
pub struct BodySizeLimit;

#[derive(Debug)]
struct BodyTooLarge(usize);

impl std::fmt::Display for BodyTooLarge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "response body exceeds the limit of {} bytes", self.0)
    }
}

impl std::error::Error for BodyTooLarge {}

#[cfg_attr(not(target_arch = "wasm32"), async_trait::async_trait)]
#[cfg_attr(target_arch = "wasm32", async_trait::async_trait(?Send))]
impl reqwest_middleware::Middleware for BodySizeLimit {
    async fn handle(
        &self,
        req: reqwest::Request,
        extensions: &mut http::Extensions,
        next: reqwest_middleware::Next<'_>,
    ) -> reqwest_middleware::Result<reqwest::Response> {
        let Some(&MaxBodySize(max)) = extensions.get::<MaxBodySize>() else {
            return next.run(req, extensions).await;
        };
        let mut resp = next.run(req, extensions).await?;
        let too_large = || reqwest_middleware::Error::middleware(BodyTooLarge(max));
        let capacity = match resp.content_length() {
            Some(len) if len > max as u64 => return Err(too_large()),
            Some(len) => (len as usize).min(MAX_PREALLOC_SIZE),
            None => 0,
        };

        let mut builder = http::Response::builder()
            .status(resp.status())
            .version(resp.version());
        if let Some(headers) = builder.headers_mut() {
            *headers = resp.headers().clone();
        }
        let builder = reqwest::ResponseBuilderExt::url(builder, resp.url().clone());

        let mut body = Vec::with_capacity(capacity);
        while let Some(chunk) = resp.chunk().await? {
            if chunk.len() > max - body.len() {
                return Err(too_large());
            }
            body.extend_from_slice(&chunk);
        }
        let resp = builder
            .body(body)
            .map_err(reqwest_middleware::Error::middleware)?;
        Ok(reqwest::Response::from(resp))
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

    #[cfg(feature = "reqwest_http_cache_manager_moka")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn body_size_limit_applies_before_the_cache_buffers() {
        use crate::HrefFetcher;
        use std::time::{Duration, Instant};

        let mut s = mockito::Server::new_async().await;
        // No Content-Length; the rest of the body only arrives after 3 s.
        s.mock("GET", "/big")
            .with_status(200)
            .with_chunked_body(|w| {
                w.write_all(&[0; 1024])?;
                w.flush()?;
                std::thread::sleep(Duration::from_secs(3));
                w.write_all(&[0; 1024])
            })
            .create();
        s.mock("GET", "/small.png")
            .with_status(200)
            .with_header("content-type", "image/png")
            .with_body(include_bytes!("../test_data/gray.png"))
            .create();

        let resolver = HttpCacheReqwestResolver::from_cache_options(
            http_cache_reqwest::MokaManager::default(),
            CacheMode::Default,
            HttpCacheOptions::default(),
        )
        .with_options(HttpOptions::new().with_max_body_size(512));
        let start = Instant::now();
        assert!(resolver.fetch(&format!("{}/big", s.url())).is_none());
        assert!(start.elapsed() < Duration::from_secs(3));

        let resolver = resolver.with_options(HttpOptions::new());
        assert!(resolver.fetch(&format!("{}/small.png", s.url())).is_some());
    }
}
