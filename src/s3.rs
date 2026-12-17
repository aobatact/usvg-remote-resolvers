use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::HrefStringResolver;

/// The default maximum object size (64 MiB) accepted by [`CachedS3Resolver`].
pub const DEFAULT_MAX_BODY_SIZE: usize = 64 * 1024 * 1024;

/// The default operation timeout (30 seconds) of [`CachedS3Resolver`].
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Upper bound on the buffer pre-allocated from `Content-Length`.
const MAX_PREALLOC_SIZE: usize = 1024 * 1024;

/// Check if the `href` is a valid S3 URL (`s3://bucket/key`, scheme matched
/// case-insensitively).
pub fn is_s3_url(href: &str) -> bool {
    parse_s3_url(href).is_some()
}

/// An object referenced by an `s3://` URL.
#[derive(Debug, PartialEq)]
struct S3Location<'a> {
    bucket: &'a str,
    key: &'a str,
    version_id: Option<&'a str>,
}

impl S3Location<'_> {
    /// The canonical URL of this object, used as the cache key and in logs.
    fn canonical_url(&self) -> String {
        match self.version_id {
            Some(v) => format!("s3://{}/{}?versionId={}", self.bucket, self.key, v),
            None => format!("s3://{}/{}", self.bucket, self.key),
        }
    }
}

fn has_s3_scheme(href: &str) -> bool {
    href.get(..5)
        .is_some_and(|s| s.eq_ignore_ascii_case("s3://"))
}

/// Parse an `s3://bucket/key[?versionId=id][#fragment]` URL.
///
/// The fragment is ignored. A trailing `?versionId=...` selects an object
/// version; any other `?` is kept as part of the key, since S3 keys may
/// contain it.
fn parse_s3_url(href: &str) -> Option<S3Location<'_>> {
    if !has_s3_scheme(href) {
        return None;
    }
    let rest = &href[5..];
    let rest = rest.split_once('#').map_or(rest, |(r, _)| r);
    let (rest, version_id) = match rest.rsplit_once("?versionId=") {
        Some((r, v)) if !v.is_empty() && !v.contains(['?', '&']) => (r, Some(v)),
        _ => (rest, None),
    };
    let (bucket, key) = rest.split_once('/')?;
    if bucket.is_empty() || key.is_empty() {
        return None;
    }
    Some(S3Location {
        bucket,
        key,
        version_id,
    })
}

/// Cached entry stored by [`S3CacheStore`] implementations.
#[derive(Debug, Clone)]
pub struct S3CacheEntry {
    /// The ETag returned by S3 for this object.
    pub etag: String,
    /// The content type of the object (e.g. `"image/png"`).
    pub content_type: Option<String>,
    /// The raw body bytes of the object.
    pub body: Arc<Vec<u8>>,
}

/// Trait for storing and retrieving cached S3 objects.
///
/// Implement this trait to provide a custom cache backend (in-memory, disk, Redis, etc.).
pub trait S3CacheStore: Send + Sync {
    /// Look up a cached entry by its S3 URL (`s3://bucket/key`, or
    /// `s3://bucket/key?versionId=id` for a specific version).
    fn get(&self, href: &str) -> Option<S3CacheEntry>;
    /// Store a cache entry for the given S3 URL.
    fn put(&self, href: &str, entry: S3CacheEntry);
    /// Remove the cache entry for the given S3 URL, if any.
    ///
    /// Called when the object changed but the new version cannot be cached
    /// (S3 returned no ETag). The default implementation does nothing.
    fn remove(&self, href: &str) {
        let _ = href;
    }
}

/// A no-op cache store that never caches anything.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopS3CacheStore;

/// An in-memory cache store backed by [`moka::sync::Cache`].
#[cfg(feature = "s3_cache_moka")]
#[derive(Debug, Clone)]
pub struct MokaS3CacheStore {
    cache: moka::sync::Cache<String, S3CacheEntry>,
}

#[cfg(feature = "s3_cache_moka")]
impl MokaS3CacheStore {
    /// Create a new `MokaS3CacheStore` with the given max capacity.
    pub fn new(max_capacity: u64) -> Self {
        Self {
            cache: moka::sync::Cache::new(max_capacity),
        }
    }

    /// Create a new `MokaS3CacheStore` from an existing [`moka::sync::Cache`].
    pub fn from_cache(cache: moka::sync::Cache<String, S3CacheEntry>) -> Self {
        Self { cache }
    }
}

#[cfg(feature = "s3_cache_moka")]
impl From<moka::sync::Cache<String, S3CacheEntry>> for MokaS3CacheStore {
    fn from(cache: moka::sync::Cache<String, S3CacheEntry>) -> Self {
        Self { cache }
    }
}

#[cfg(feature = "s3_cache_moka")]
impl S3CacheStore for MokaS3CacheStore {
    fn get(&self, href: &str) -> Option<S3CacheEntry> {
        self.cache.get(href)
    }
    fn put(&self, href: &str, entry: S3CacheEntry) {
        self.cache.insert(href.to_string(), entry);
    }
    fn remove(&self, href: &str) {
        self.cache.invalidate(href);
    }
}

impl S3CacheStore for NoopS3CacheStore {
    fn get(&self, _href: &str) -> Option<S3CacheEntry> {
        None
    }
    fn put(&self, _href: &str, _entry: S3CacheEntry) {}
}

/// A resolver that fetches images from S3 without caching.
///
/// This is an alias for [`CachedS3Resolver`] with [`NoopS3CacheStore`].
pub type S3Resolver = CachedS3Resolver<NoopS3CacheStore>;

/// A resolver that fetches images from S3 with ETag-based caching.
///
/// On the first request for a given `s3://` URL, the object is fetched and stored in the
/// provided [`S3CacheStore`]. On subsequent requests, a conditional GET is issued using
/// `If-None-Match` with the cached ETag. If S3 returns 304 Not Modified, the cached
/// body is reused without re-downloading.
///
/// When used with [`NoopS3CacheStore`] (via the [`S3Resolver`] type alias), no caching
/// is performed and every request fetches the object from S3.
///
/// This resolver handles `s3://bucket/key` URLs (optionally with
/// `?versionId=id`). It must be used inside a multi-threaded [`tokio`]
/// runtime and blocks the current thread while resolving images. Outside a
/// runtime, or inside a `current_thread` runtime, it logs a warning and
/// resolves nothing instead of panicking.
///
/// # Untrusted SVG content
///
/// Objects are read with the client's credentials from any bucket the SVG
/// names. When rendering untrusted SVGs, restrict which objects may be read
/// with [`with_object_filter`](Self::with_object_filter). Object size and
/// request duration are bounded by
/// [`with_max_body_size`](Self::with_max_body_size) and
/// [`with_timeout`](Self::with_timeout).
#[derive(Clone)]
pub struct CachedS3Resolver<C> {
    client: aws_sdk_s3::Client,
    cache: C,
    max_body_size: usize,
    timeout: Option<Duration>,
    object_filter: Option<Arc<ObjectFilter>>,
}

type ObjectFilter = dyn Fn(&str, &str) -> bool + Send + Sync;

impl<C: fmt::Debug> fmt::Debug for CachedS3Resolver<C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CachedS3Resolver")
            .field("client", &self.client)
            .field("cache", &self.cache)
            .field("max_body_size", &self.max_body_size)
            .field("timeout", &self.timeout)
            .field("object_filter", &self.object_filter.as_ref().map(|_| ".."))
            .finish()
    }
}

impl S3Resolver {
    /// Create a new `S3Resolver` with no caching.
    pub fn new(client: aws_sdk_s3::Client) -> Self {
        CachedS3Resolver::from_cache(client, NoopS3CacheStore)
    }

    /// Add caching to this resolver using the given cache store.
    pub fn with_cache<C: S3CacheStore>(self, cache: C) -> CachedS3Resolver<C> {
        CachedS3Resolver {
            client: self.client,
            cache,
            max_body_size: self.max_body_size,
            timeout: self.timeout,
            object_filter: self.object_filter,
        }
    }
}

impl<C: S3CacheStore> CachedS3Resolver<C> {
    /// Create a new `CachedS3Resolver` with the given S3 client and cache store.
    pub fn from_cache(client: aws_sdk_s3::Client, cache: C) -> Self {
        Self {
            client,
            cache,
            max_body_size: DEFAULT_MAX_BODY_SIZE,
            timeout: Some(DEFAULT_TIMEOUT),
            object_filter: None,
        }
    }

    /// Get the underlying [`Client`](`aws_sdk_s3::Client`) of this resolver.
    pub fn client(&self) -> &aws_sdk_s3::Client {
        &self.client
    }

    /// Get a reference to the cache store.
    pub fn cache(&self) -> &C {
        &self.cache
    }

    /// Set the maximum accepted object size in bytes.
    ///
    /// Objects whose `Content-Length` or actual body exceeds this size are
    /// rejected and the resolver returns `None`.
    pub fn with_max_body_size(mut self, max_body_size: usize) -> Self {
        self.max_body_size = max_body_size;
        self
    }

    /// Set the operation timeout of each `GetObject` request.
    ///
    /// It bounds the request until the response headers arrive, including
    /// retries. Stalled body downloads are handled by the SDK's stalled
    /// stream protection, which is enabled by default.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Do not override the timeout; the client's timeout configuration applies.
    pub fn without_timeout(mut self) -> Self {
        self.timeout = None;
        self
    }

    /// Only read objects for which `filter(bucket, key)` returns `true`.
    ///
    /// ```no_run
    /// # fn f(client: aws_sdk_s3::Client) {
    /// use usvg_remote_resolvers::s3::S3Resolver;
    ///
    /// let resolver = S3Resolver::new(client)
    ///     .with_object_filter(|bucket, key| bucket == "assets" && key.starts_with("images/"));
    /// # }
    /// ```
    pub fn with_object_filter<F>(mut self, filter: F) -> Self
    where
        F: Fn(&str, &str) -> bool + Send + Sync + 'static,
    {
        self.object_filter = Some(Arc::new(filter));
        self
    }

    fn permits(&self, loc: &S3Location<'_>) -> bool {
        match &self.object_filter {
            Some(filter) if !filter(loc.bucket, loc.key) => {
                crate::utils::log_warn!(
                    "S3 object '{}' rejected by the object filter",
                    loc.canonical_url()
                );
                false
            }
            _ => true,
        }
    }

    async fn fetch_async(&self, loc: &S3Location<'_>) -> Option<crate::FetchedResource> {
        use aws_sdk_s3::error::DisplayErrorContext;

        let url = loc.canonical_url();
        let cached = self.cache.get(&url);

        let mut req = self.client.get_object().bucket(loc.bucket).key(loc.key);
        if let Some(version_id) = loc.version_id {
            req = req.version_id(version_id);
        }
        if let Some(ref cached) = cached {
            req = req.if_none_match(&cached.etag);
        }
        let result = match self.timeout {
            Some(timeout) => {
                let timeout_config = aws_sdk_s3::config::timeout::TimeoutConfig::builder()
                    .operation_timeout(timeout)
                    .build();
                req.customize()
                    .config_override(aws_sdk_s3::Config::builder().timeout_config(timeout_config))
                    .send()
                    .await
            }
            None => req.send().await,
        };

        let resp = match result {
            Ok(resp) => resp,
            Err(err) => {
                let not_modified = err
                    .raw_response()
                    .is_some_and(|r| r.status().as_u16() == 304);
                if !not_modified {
                    crate::utils::log_warn!(
                        "S3 request failed for '{}': {}",
                        url,
                        DisplayErrorContext(&err)
                    );
                    return None;
                }
                let Some(cached) = cached else {
                    crate::utils::log_warn!(
                        "S3 returned 304 Not Modified for '{}' but it is no longer cached",
                        url
                    );
                    return None;
                };
                return Some(crate::FetchedResource {
                    content_type: cached.content_type,
                    body: cached.body,
                });
            }
        };

        let too_large = || {
            crate::utils::log_warn!(
                "S3 object '{}' exceeds the limit of {} bytes",
                url,
                self.max_body_size
            );
        };
        let content_length = resp.content_length().and_then(|l| u64::try_from(l).ok());
        if content_length.is_some_and(|l| l > self.max_body_size as u64) {
            too_large();
            return None;
        }
        let etag = resp.e_tag().filter(|e| !e.is_empty()).map(str::to_string);
        let content_type = resp.content_type().map(str::to_string);

        // Checked above: fits in `usize`.
        let capacity = content_length.map_or(0, |l| (l as usize).min(MAX_PREALLOC_SIZE));
        let mut body = Vec::with_capacity(capacity);
        let mut stream = resp.body;
        loop {
            match stream.try_next().await {
                Ok(Some(chunk)) => {
                    if chunk.len() > self.max_body_size - body.len() {
                        too_large();
                        return None;
                    }
                    body.extend_from_slice(&chunk);
                }
                Ok(None) => break,
                Err(e) => {
                    crate::utils::log_warn!(
                        "failed to read S3 response body for '{}': {}",
                        url,
                        DisplayErrorContext(&e)
                    );
                    return None;
                }
            }
        }
        let body = Arc::new(body);

        match etag {
            Some(etag) => self.cache.put(
                &url,
                S3CacheEntry {
                    etag,
                    content_type: content_type.clone(),
                    body: Arc::clone(&body),
                },
            ),
            // The object changed but cannot be revalidated: drop the stale entry.
            None if cached.is_some() => self.cache.remove(&url),
            None => {}
        }

        Some(crate::FetchedResource { content_type, body })
    }
}

impl From<aws_sdk_s3::Client> for S3Resolver {
    fn from(client: aws_sdk_s3::Client) -> Self {
        Self::new(client)
    }
}

impl<C: S3CacheStore> crate::HrefFetcher for CachedS3Resolver<C> {
    fn fetch(&self, href: &str) -> Option<crate::FetchedResource> {
        let Some(loc) = parse_s3_url(href) else {
            if has_s3_scheme(href) {
                crate::utils::log_warn!("invalid S3 URL: '{}'", crate::utils::RedactedHref(href));
            }
            return None;
        };
        if !self.permits(&loc) {
            return None;
        }
        crate::utils::block_on(self.fetch_async(&loc))?
    }
}

impl<C: S3CacheStore> HrefStringResolver<'_> for CachedS3Resolver<C> {
    fn is_target(&self, href: &str) -> bool {
        is_s3_url(href)
    }
    fn get_image_kind(&self, href: &str, options: &usvg::Options) -> Option<usvg::ImageKind> {
        let loc = parse_s3_url(href)?;
        let fetched = crate::HrefFetcher::fetch(self, href)?;
        crate::fetched_into_image_kind(loc.key, fetched, options)
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    use crate::HrefFetcher;
    use std::collections::HashMap;
    use std::sync::Mutex;

    fn loc<'a>(bucket: &'a str, key: &'a str, version_id: Option<&'a str>) -> S3Location<'a> {
        S3Location {
            bucket,
            key,
            version_id,
        }
    }

    #[test]
    fn test_parse_s3_url() {
        assert_eq!(
            parse_s3_url("s3://my-bucket/path/to/image.png"),
            Some(loc("my-bucket", "path/to/image.png", None))
        );
        assert_eq!(
            parse_s3_url("s3://bucket/key"),
            Some(loc("bucket", "key", None))
        );
        assert_eq!(
            parse_s3_url("S3://bucket/key"),
            Some(loc("bucket", "key", None))
        );
        assert_eq!(
            parse_s3_url("s3://bucket/a.png#frag"),
            Some(loc("bucket", "a.png", None))
        );
        assert_eq!(
            parse_s3_url("s3://bucket/a.png?versionId=v1#frag"),
            Some(loc("bucket", "a.png", Some("v1")))
        );
        // Other `?` are part of the key.
        assert_eq!(
            parse_s3_url("s3://bucket/a?b.png"),
            Some(loc("bucket", "a?b.png", None))
        );
        assert_eq!(parse_s3_url("s3://bucket/"), None);
        assert_eq!(parse_s3_url("s3:///key"), None);
        assert_eq!(parse_s3_url("s3://bucket/#frag"), None);
        assert_eq!(parse_s3_url("https://example.com"), None);
        assert_eq!(parse_s3_url("s3:"), None);
    }

    #[test]
    fn test_is_s3_url() {
        assert!(is_s3_url("s3://bucket/key"));
        assert!(is_s3_url("S3://bucket/key"));
        assert!(!is_s3_url("s3://bucket/"));
        assert!(!is_s3_url("https://example.com"));
        assert!(!is_s3_url("file:///path"));
    }

    fn client(endpoint: &str) -> aws_sdk_s3::Client {
        use aws_sdk_s3::config::{BehaviorVersion, Credentials, Region};
        let config = aws_sdk_s3::Config::builder()
            .behavior_version(BehaviorVersion::latest())
            .region(Region::new("us-east-1"))
            .endpoint_url(endpoint)
            .force_path_style(true)
            .credentials_provider(Credentials::new("id", "secret", None, None, "test"))
            .build();
        aws_sdk_s3::Client::from_conf(config)
    }

    #[derive(Default)]
    struct MapStore(Mutex<HashMap<String, S3CacheEntry>>);

    impl S3CacheStore for MapStore {
        fn get(&self, href: &str) -> Option<S3CacheEntry> {
            self.0.lock().unwrap().get(href).cloned()
        }
        fn put(&self, href: &str, entry: S3CacheEntry) {
            self.0.lock().unwrap().insert(href.to_string(), entry);
        }
        fn remove(&self, href: &str) {
            self.0.lock().unwrap().remove(href);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn fetch_object() {
        let mut s = mockito::Server::new_async().await;
        s.mock("GET", "/bucket/gray.png")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("content-type", "image/png; charset=binary")
            .with_body(include_bytes!("../test_data/gray.png"))
            .create_async()
            .await;
        let resolver = S3Resolver::new(client(&s.url()));
        let href = "S3://bucket/gray.png#frag";
        assert!(resolver.is_target(href));
        assert!(matches!(
            resolver.get_image_kind(href, &usvg::Options::default()),
            Some(usvg::ImageKind::PNG(_))
        ));
    }

    #[tokio::test]
    async fn current_thread_runtime_does_not_panic() {
        let mut s = mockito::Server::new_async().await;
        let mock = s
            .mock("GET", mockito::Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let resolver = S3Resolver::new(client(&s.url()));
        assert!(resolver.fetch("s3://bucket/gray.png").is_none());
        mock.assert_async().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn body_size_limit() {
        let mut s = mockito::Server::new_async().await;
        s.mock("GET", "/bucket/fixed")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_body(vec![0u8; 100])
            .create_async()
            .await;
        s.mock("GET", "/bucket/chunked")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_chunked_body(|w| {
                for _ in 0..10 {
                    w.write_all(&[0u8; 10])?;
                }
                Ok(())
            })
            .create_async()
            .await;
        let resolver = S3Resolver::new(client(&s.url()));
        let limited = resolver.clone().with_max_body_size(99);
        for key in ["fixed", "chunked"] {
            let href = format!("s3://bucket/{key}");
            assert_eq!(resolver.fetch(&href).unwrap().body.len(), 100, "{key}");
            assert!(limited.fetch(&href).is_none(), "{key}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn object_filter() {
        let mut s = mockito::Server::new_async().await;
        s.mock("GET", "/assets/a.png")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_body(b"a")
            .create_async()
            .await;
        let secret = s
            .mock("GET", "/secrets/a.png")
            .match_query(mockito::Matcher::Any)
            .expect(0)
            .create_async()
            .await;
        let resolver =
            S3Resolver::new(client(&s.url())).with_object_filter(|bucket, _| bucket == "assets");
        assert!(resolver.fetch("s3://assets/a.png").is_some());
        assert!(resolver.fetch("s3://secrets/a.png").is_none());
        secret.assert_async().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn etag_cache() {
        let mut s = mockito::Server::new_async().await;
        let resolver = S3Resolver::new(client(&s.url())).with_cache(MapStore::default());
        let href = "s3://bucket/a.png";

        // First fetch stores the ETag.
        let first = s
            .mock("GET", "/bucket/a.png")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_header("etag", "\"v1\"")
            .with_body(b"one")
            .create_async()
            .await;
        assert_eq!(resolver.fetch(href).unwrap().body.as_slice(), b"one");
        assert_eq!(resolver.cache().get(href).unwrap().etag, "\"v1\"");
        first.remove_async().await;

        // 304 reuses the cached body.
        let not_modified = s
            .mock("GET", "/bucket/a.png")
            .match_query(mockito::Matcher::Any)
            .match_header("if-none-match", "\"v1\"")
            .with_status(304)
            .create_async()
            .await;
        assert_eq!(resolver.fetch(href).unwrap().body.as_slice(), b"one");
        not_modified.assert_async().await;
        not_modified.remove_async().await;

        // A changed object without an ETag evicts the stale entry.
        s.mock("GET", "/bucket/a.png")
            .match_query(mockito::Matcher::Any)
            .with_status(200)
            .with_body(b"two")
            .create_async()
            .await;
        assert_eq!(resolver.fetch(href).unwrap().body.as_slice(), b"two");
        assert!(resolver.cache().get(href).is_none());
    }
}
