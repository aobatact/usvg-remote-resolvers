//! Request policy shared by the reqwest-based resolvers.
//!
//! [`HttpOptions`] bounds what a resolver will fetch: the response size, the
//! request duration, the redirects it follows and which URLs it may request.
//! The defaults are meant for SVGs from untrusted sources, except that any
//! host is allowed; restrict hosts with [`HttpOptions::with_url_filter`].
//!
//! # Credentials
//!
//! Do not put credentials (`Authorization`, `Cookie`, API keys, ...) in the
//! client's default headers, e.g. with
//! [`reqwest::ClientBuilder::default_headers`]: reqwest adds default headers
//! to every request, so they are also sent to every host a redirect points
//! to. Use [`HttpOptions::with_sensitive_header`] instead, which only sends
//! the header to the origin of the requested URL.

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName, HeaderValue};

/// The URL type passed to [`HttpOptions::with_url_filter`] filters.
pub use url::Url;

use crate::url_util::{is_downgrade, parse_http_url, resolve_redirect, Redacted};

/// The default maximum response body size (64 MiB).
pub const DEFAULT_MAX_BODY_SIZE: usize = 64 * 1024 * 1024;

/// The default total timeout of a request, including reading the body (30 seconds).
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// The default maximum number of redirects followed.
pub const DEFAULT_MAX_REDIRECTS: usize = 10;

/// Upper bound on the buffer pre-allocated from a `Content-Length` header, so
/// that a server cannot force a large allocation without sending data.
const MAX_PREALLOC_SIZE: usize = 1024 * 1024;

type UrlFilter = dyn Fn(&Url) -> bool + Send + Sync;

/// Limits applied by the reqwest-based resolvers to every fetch.
///
/// # Redirects
///
/// The resolvers follow redirects themselves, so that [`max_redirects`](Self::with_max_redirects),
/// the `https` → `http` check and the URL filter apply to every hop. This
/// requires a client that does not follow redirects on its own, i.e. one
/// built with [`reqwest::redirect::Policy::none()`]; the `Default` resolvers
/// and [`client_builder`] / [`blocking_client_builder`] do this.
///
/// If the client follows redirects itself, only the final URL is checked
/// (after the request has been sent, but before the body is used).
///
/// Headers added with [`with_sensitive_header`](Self::with_sensitive_header)
/// are sent only while the requests stay on the origin (scheme, host and
/// port) of the requested URL. Once a redirect leaves that origin they are no
/// longer sent, even if a later redirect comes back. The client's default
/// headers cannot be removed per request and are sent on every hop.
///
/// ```
/// use usvg_remote_resolvers::http::HttpOptions;
///
/// let options = HttpOptions::new()
///     .with_max_body_size(8 * 1024 * 1024)
///     .with_url_filter(|url| {
///         url.scheme() == "https" && url.host_str() == Some("images.example.com")
///     });
/// ```
#[derive(Clone)]
pub struct HttpOptions {
    max_body_size: usize,
    timeout: Option<Duration>,
    max_redirects: usize,
    allow_https_to_http: bool,
    url_filter: Option<Arc<UrlFilter>>,
    sensitive_headers: HeaderMap,
}

impl Default for HttpOptions {
    fn default() -> Self {
        Self {
            max_body_size: DEFAULT_MAX_BODY_SIZE,
            timeout: Some(DEFAULT_TIMEOUT),
            max_redirects: DEFAULT_MAX_REDIRECTS,
            allow_https_to_http: false,
            url_filter: None,
            sensitive_headers: HeaderMap::new(),
        }
    }
}

impl fmt::Debug for HttpOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpOptions")
            .field("max_body_size", &self.max_body_size)
            .field("timeout", &self.timeout)
            .field("max_redirects", &self.max_redirects)
            .field("allow_https_to_http", &self.allow_https_to_http)
            .field("url_filter", &self.url_filter.as_ref().map(|_| ".."))
            .field(
                "sensitive_headers",
                &self.sensitive_headers.keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl HttpOptions {
    /// Create `HttpOptions` with the default settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the maximum accepted response body size in bytes.
    ///
    /// Responses whose `Content-Length` or actual body exceeds this size are
    /// rejected and the resolver returns `None`.
    pub fn with_max_body_size(mut self, max_body_size: usize) -> Self {
        self.max_body_size = max_body_size;
        self
    }

    /// Set the total timeout of each request, from connecting until the body
    /// has been read. It is applied per request, in addition to any timeout
    /// configured on the client.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Do not set a per-request timeout; only the client's timeout applies.
    pub fn without_timeout(mut self) -> Self {
        self.timeout = None;
        self
    }

    /// Set the maximum number of redirects to follow. `0` disables redirects.
    pub fn with_max_redirects(mut self, max_redirects: usize) -> Self {
        self.max_redirects = max_redirects;
        self
    }

    /// Allow (`true`) or reject (`false`, the default) redirects from an
    /// `https` URL to an `http` URL.
    pub fn allow_https_to_http_redirects(mut self, allow: bool) -> Self {
        self.allow_https_to_http = allow;
        self
    }

    /// Only request URLs for which `filter` returns `true`.
    ///
    /// The filter receives the parsed absolute URL of the initial request and
    /// of every redirect target. Returning `false` aborts the fetch. Prefer
    /// checking structured parts such as [`Url::scheme`] and [`Url::host_str`]
    /// over string prefixes, which are easy to bypass
    /// (e.g. `https://images.example.com.evil.net/`).
    pub fn with_url_filter<F>(mut self, filter: F) -> Self
    where
        F: Fn(&Url) -> bool + Send + Sync + 'static,
    {
        self.url_filter = Some(Arc::new(filter));
        self
    }

    /// Add a header that carries credentials, such as `Authorization`.
    ///
    /// The header is sent only to the origin (scheme, host and port) of the
    /// requested URL, including same-origin redirects. It is dropped as soon
    /// as a redirect leaves that origin, like reqwest does for its own
    /// redirects. The value is marked as sensitive so that it is not shown
    /// in `Debug` output.
    ///
    /// ```
    /// use usvg_remote_resolvers::http::HttpOptions;
    /// use reqwest::header::{HeaderValue, AUTHORIZATION};
    ///
    /// let options = HttpOptions::new()
    ///     .with_sensitive_header(AUTHORIZATION, HeaderValue::from_static("Bearer token"));
    /// ```
    pub fn with_sensitive_header(mut self, name: HeaderName, mut value: HeaderValue) -> Self {
        value.set_sensitive(true);
        self.sensitive_headers.append(name, value);
        self
    }

    /// The headers added with [`with_sensitive_header`](Self::with_sensitive_header).
    pub fn sensitive_headers(&self) -> &HeaderMap {
        &self.sensitive_headers
    }

    /// The maximum accepted response body size in bytes.
    pub fn max_body_size(&self) -> usize {
        self.max_body_size
    }

    /// The per-request timeout, if any.
    pub fn timeout(&self) -> Option<Duration> {
        self.timeout
    }

    /// The maximum number of redirects followed.
    pub fn max_redirects(&self) -> usize {
        self.max_redirects
    }

    fn permits(&self, url: &Url) -> bool {
        match &self.url_filter {
            Some(filter) if !filter(url) => {
                crate::utils::log_warn!("URL '{}' rejected by the URL filter", Redacted(url));
                false
            }
            _ => true,
        }
    }

    /// Decide what to do with a response to a request for `url`.
    ///
    /// `response_url` is the URL reported by the response, which differs from
    /// `url` only if the client followed redirects on its own.
    fn inspect(
        &self,
        url: &Url,
        redirects: &mut usize,
        response_url: &Url,
        status: reqwest::StatusCode,
        headers: &reqwest::header::HeaderMap,
    ) -> Option<Step> {
        // The client followed redirects on its own: check where it ended up.
        if response_url != url
            && (!self.permits(response_url) || !self.permits_redirect(url, response_url))
        {
            return None;
        }
        if matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308) {
            let Some(location) = headers
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
            else {
                crate::utils::log_warn!(
                    "redirect ({}) without Location header for '{}'",
                    status,
                    Redacted(response_url)
                );
                return None;
            };
            let Some(next) = resolve_redirect(response_url, location) else {
                crate::utils::log_warn!(
                    "invalid redirect Location for '{}'",
                    Redacted(response_url)
                );
                return None;
            };
            if *redirects >= self.max_redirects {
                crate::utils::log_warn!(
                    "too many redirects for '{}' (limit {})",
                    Redacted(response_url),
                    self.max_redirects
                );
                return None;
            }
            if !self.permits_redirect(response_url, &next) {
                return None;
            }
            *redirects += 1;
            return Some(Step::Redirect(next));
        }
        if !status.is_success() {
            crate::utils::log_warn!(
                "failed to fetch '{}': status {}",
                Redacted(response_url),
                status
            );
            return None;
        }
        Some(Step::Done(response_url.clone()))
    }

    fn permits_redirect(&self, from: &Url, to: &Url) -> bool {
        if !self.allow_https_to_http && is_downgrade(from, to) {
            crate::utils::log_warn!(
                "rejected redirect from https to http ('{}' -> '{}')",
                Redacted(from),
                Redacted(to)
            );
            return false;
        }
        true
    }

    /// Reject a response whose advertised length exceeds the limit, and
    /// return the capacity to pre-allocate for its body.
    fn initial_capacity(&self, content_length: Option<u64>, url: &Url) -> Option<usize> {
        match content_length {
            Some(len) if len > self.max_body_size as u64 => {
                self.warn_too_large(url);
                None
            }
            // Checked above: fits in `usize`.
            Some(len) => Some((len as usize).min(MAX_PREALLOC_SIZE)),
            None => Some(0),
        }
    }

    fn warn_too_large(&self, url: &Url) {
        crate::utils::log_warn!(
            "response body for '{}' exceeds the limit of {} bytes",
            Redacted(url),
            self.max_body_size
        );
    }
}

/// Decides which of the [`HttpOptions::sensitive_headers`] each hop gets.
struct SensitiveHeaders<'a> {
    headers: &'a HeaderMap,
    origin: url::Origin,
    on_origin: bool,
}

impl<'a> SensitiveHeaders<'a> {
    fn new(options: &'a HttpOptions, requested: &Url) -> Self {
        Self {
            headers: &options.sensitive_headers,
            origin: requested.origin(),
            on_origin: true,
        }
    }

    /// The headers to send with the request for `url`. Once a hop has left
    /// the origin of the requested URL, no headers are sent any more.
    fn for_hop(&mut self, url: &Url) -> HeaderMap {
        self.on_origin &= url.origin() == self.origin;
        if self.on_origin {
            self.headers.clone()
        } else {
            HeaderMap::new()
        }
    }
}

/// Result of a single request.
enum Step {
    /// The response body should be read; carries the URL that served it.
    Done(Url),
    /// Follow a redirect to this URL.
    Redirect(Url),
}

/// A fetched resource along with the requested and the final URL.
pub(crate) struct Fetched {
    pub(crate) resource: crate::FetchedResource,
    pub(crate) requested: Url,
    pub(crate) final_url: Url,
}

impl Fetched {
    pub(crate) fn into_image_kind(self, options: &usvg::Options) -> Option<usvg::ImageKind> {
        crate::url_util::fetched_into_image_kind(
            self.resource,
            &self.requested,
            &self.final_url,
            options,
        )
    }
}

/// Parse `href` for fetching, logging if it is not an `http`/`https` URL.
pub(crate) fn parse_target(href: &str) -> Option<Url> {
    let url = parse_http_url(href);
    if url.is_none() {
        crate::utils::log_warn!("not a valid http/https URL");
    }
    url
}

/// Whether `href` is an `http`/`https` URL handled by the HTTP resolvers.
pub(crate) fn is_target(href: &str) -> bool {
    parse_http_url(href).is_some()
}

/// Format a reqwest error without the URL it carries, which may contain
/// credentials or signed-URL tokens.
pub(crate) fn display_error(e: reqwest::Error) -> String {
    e.without_url().to_string()
}

#[cfg(any(feature = "reqwest", feature = "reqwest_http_cache"))]
mod async_impl {
    use super::*;
    use std::future::Future;

    /// A [`reqwest::ClientBuilder`] that does not follow redirects, so that
    /// [`HttpOptions`] can check every hop. Used by the `Default` resolvers.
    ///
    /// Default headers set on this builder are sent on every hop, including
    /// redirects to other hosts; see [the module docs](super#credentials).
    pub fn client_builder() -> reqwest::ClientBuilder {
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none())
    }

    pub(crate) fn default_client() -> reqwest::Client {
        client_builder()
            .build()
            .expect("failed to build the default reqwest client")
    }

    /// Fetch `url`, following redirects according to `options`.
    ///
    /// `send` performs a single GET request (with the given timeout and
    /// extra headers) and returns the response or a displayable error.
    pub(crate) async fn fetch<F, Fut>(options: &HttpOptions, url: Url, send: F) -> Option<Fetched>
    where
        F: Fn(Url, Option<Duration>, HeaderMap) -> Fut,
        Fut: Future<Output = Result<reqwest::Response, String>>,
    {
        let requested = url.clone();
        let mut sensitive = SensitiveHeaders::new(options, &requested);
        let mut url = url;
        let mut redirects = 0;
        loop {
            if !options.permits(&url) {
                return None;
            }
            let headers = sensitive.for_hop(&url);
            let mut resp = match send(url.clone(), options.timeout, headers).await {
                Ok(resp) => resp,
                Err(e) => {
                    crate::utils::log_warn!("failed to fetch '{}': {}", Redacted(&url), e);
                    return None;
                }
            };
            let final_url = match options.inspect(
                &url,
                &mut redirects,
                resp.url(),
                resp.status(),
                resp.headers(),
            )? {
                Step::Redirect(next) => {
                    url = next;
                    continue;
                }
                Step::Done(final_url) => final_url,
            };
            let content_type = crate::utils::content_type_of(resp.headers());
            let mut body =
                Vec::with_capacity(options.initial_capacity(resp.content_length(), &final_url)?);
            loop {
                match resp.chunk().await {
                    Ok(Some(chunk)) => {
                        if chunk.len() > options.max_body_size - body.len() {
                            options.warn_too_large(&final_url);
                            return None;
                        }
                        body.extend_from_slice(&chunk);
                    }
                    Ok(None) => break,
                    Err(e) => {
                        crate::utils::log_warn!(
                            "failed to read response body for '{}': {}",
                            Redacted(&final_url),
                            display_error(e)
                        );
                        return None;
                    }
                }
            }
            return Some(Fetched {
                resource: crate::FetchedResource {
                    content_type,
                    body: Arc::new(body),
                },
                requested,
                final_url,
            });
        }
    }
}
#[cfg(any(feature = "reqwest", feature = "reqwest_http_cache"))]
pub use async_impl::client_builder;
#[cfg(any(feature = "reqwest", feature = "reqwest_http_cache"))]
pub(crate) use async_impl::{default_client, fetch};

#[cfg(feature = "reqwest_blocking")]
mod blocking_impl {
    use super::*;
    use std::io::Read;

    /// A [`reqwest::blocking::ClientBuilder`] that does not follow redirects,
    /// so that [`HttpOptions`] can check every hop. Used by the `Default`
    /// blocking resolver.
    ///
    /// Default headers set on this builder are sent on every hop, including
    /// redirects to other hosts; see [the module docs](super#credentials).
    pub fn blocking_client_builder() -> reqwest::blocking::ClientBuilder {
        reqwest::blocking::Client::builder().redirect(reqwest::redirect::Policy::none())
    }

    pub(crate) fn default_blocking_client() -> reqwest::blocking::Client {
        blocking_client_builder()
            .build()
            .expect("failed to build the default reqwest blocking client")
    }

    /// Blocking counterpart of [`fetch`](super::fetch).
    pub(crate) fn fetch_blocking(
        options: &HttpOptions,
        client: &reqwest::blocking::Client,
        url: Url,
    ) -> Option<Fetched> {
        let requested = url.clone();
        let mut sensitive = SensitiveHeaders::new(options, &requested);
        let mut url = url;
        let mut redirects = 0;
        loop {
            if !options.permits(&url) {
                return None;
            }
            let headers = sensitive.for_hop(&url);
            let mut request = client.get(url.clone()).headers(headers);
            if let Some(timeout) = options.timeout {
                request = request.timeout(timeout);
            }
            let resp = match request.send() {
                Ok(resp) => resp,
                Err(e) => {
                    crate::utils::log_warn!(
                        "failed to fetch '{}': {}",
                        Redacted(&url),
                        display_error(e)
                    );
                    return None;
                }
            };
            let final_url = match options.inspect(
                &url,
                &mut redirects,
                resp.url(),
                resp.status(),
                resp.headers(),
            )? {
                Step::Redirect(next) => {
                    url = next;
                    continue;
                }
                Step::Done(final_url) => final_url,
            };
            let content_type = crate::utils::content_type_of(resp.headers());
            let mut body =
                Vec::with_capacity(options.initial_capacity(resp.content_length(), &final_url)?);
            let limit = (options.max_body_size as u64).saturating_add(1);
            if let Err(e) = resp.take(limit).read_to_end(&mut body) {
                crate::utils::log_warn!(
                    "failed to read response body for '{}': {:?}",
                    Redacted(&final_url),
                    e.kind()
                );
                return None;
            }
            if body.len() > options.max_body_size {
                options.warn_too_large(&final_url);
                return None;
            }
            return Some(Fetched {
                resource: crate::FetchedResource {
                    content_type,
                    body: Arc::new(body),
                },
                requested,
                final_url,
            });
        }
    }
}
#[cfg(feature = "reqwest_blocking")]
pub use blocking_impl::blocking_client_builder;
#[cfg(feature = "reqwest_blocking")]
pub(crate) use blocking_impl::{default_blocking_client, fetch_blocking};
