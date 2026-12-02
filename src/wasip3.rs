use crate::HrefStringResolver;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

/// The URL type passed to [`WasiP3HttpResolver::with_url_filter`] filters.
pub use url::Url;

/// A resolver that uses the WASIp3 `wasi:http/client` import to fetch images.
///
/// This resolver is intended for WebAssembly components compiled with
/// `--target wasm32-wasip2` and run by a host that provides the draft WASIp3
/// `wasi:http/client@0.3.0` interface. It does not use sockets directly; the
/// HTTP request is delegated to the WASI host.
///
/// # Calling context
///
/// The `usvg` image href resolver API is synchronous, while WASIp3 HTTP is
/// asynchronous, so this resolver blocks the current component task until the
/// host response is complete.
///
/// The Component Model only allows *async-lifted* export tasks to block.
/// Therefore the resolver (and any `usvg` parsing that uses it) must run
/// inside an async WASIp3 export, such as `wasi:cli/run@0.3.0` exported with
/// [`wasip3::cli::command::export!`] or a `wasi:http` handler. Calling it from
/// a plain Rust `fn main()` (a synchronous WASIp2 `wasi:cli/run` export) traps
/// with `cannot block a synchronous task before returning`.
///
/// # Example
///
/// Built as a `cdylib` for `wasm32-wasip2`:
///
/// ```no_run
/// use usvg_remote_resolvers::{HrefStringResolver, wasip3::WasiP3HttpResolver};
///
/// struct Cmd;
///
/// impl wasip3::exports::cli::run::Guest for Cmd {
///     async fn run() -> Result<(), ()> {
///         let mut options = usvg::Options::default();
///         WasiP3HttpResolver::new().set_into_options(&mut options);
///
///         let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">
///             <image href="https://example.com/image.png" width="10" height="10"/>
///         </svg>"#;
///         let _tree = usvg::Tree::from_str(svg, &options).map_err(|_| ())?;
///         Ok(())
///     }
/// }
///
/// wasip3::cli::command::export!(Cmd);
/// ```
///
/// Run it with a host that supports WASIp3, for example:
///
/// ```sh
/// wasmtime run -S p3 -S http -W component-model-async component.wasm
/// ```
///
/// # Redirects, `User-Agent`, timeouts and limits
///
/// Redirect responses (301, 302, 303, 307 and 308) are followed up to
/// [`DEFAULT_MAX_REDIRECTS`] times by default; see
/// [`with_max_redirects`](Self::with_max_redirects). Redirects from `https`
/// to `http` are rejected unless enabled with
/// [`allow_https_to_http_redirects`](Self::allow_https_to_http_redirects).
///
/// A `User-Agent` of [`DEFAULT_USER_AGENT`] is sent by default; see
/// [`with_user_agent`](Self::with_user_agent) and
/// [`without_user_agent`](Self::without_user_agent).
///
/// The connect, first-byte and between-bytes timeouts are each set to
/// [`DEFAULT_TIMEOUT`] by default; see [`with_timeout`](Self::with_timeout).
///
/// Response bodies larger than [`DEFAULT_MAX_BODY_SIZE`] are rejected; see
/// [`with_max_body_size`](Self::with_max_body_size).
///
/// User info in the URL (`https://user:password@host/`) is sent as HTTP Basic
/// authentication and is never written to log messages.
///
/// # Untrusted SVG content
///
/// By default any `http`/`https` URL is fetched, including redirect targets
/// pointing at private or internal addresses. When rendering untrusted SVGs,
/// restrict which URLs may be requested with
/// [`with_url_filter`](Self::with_url_filter); the filter is applied to the
/// initial URL and to every redirect target.
#[derive(Clone)]
pub struct WasiP3HttpResolver {
    user_agent: Option<String>,
    max_redirects: usize,
    max_body_size: usize,
    timeout: Option<Duration>,
    allow_https_to_http: bool,
    url_filter: Option<Arc<UrlFilter>>,
}

type UrlFilter = dyn Fn(&Url) -> bool + Send + Sync;

/// The default `User-Agent` sent by [`WasiP3HttpResolver`].
pub const DEFAULT_USER_AGENT: &str =
    concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

/// The default maximum number of redirects followed by [`WasiP3HttpResolver`].
pub const DEFAULT_MAX_REDIRECTS: usize = 10;

/// The default maximum response body size (64 MiB) accepted by [`WasiP3HttpResolver`].
pub const DEFAULT_MAX_BODY_SIZE: usize = 64 * 1024 * 1024;

/// The default connect, first-byte and between-bytes timeout (30 seconds) of
/// [`WasiP3HttpResolver`].
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);

/// Minimum buffer growth when the body buffer is full.
const READ_CHUNK_SIZE: usize = 16 * 1024;

/// Upper bound on the buffer pre-allocated from a `Content-Length` header, so
/// that a server cannot force a large allocation without sending data.
const MAX_PREALLOC_SIZE: usize = 1024 * 1024;

impl Default for WasiP3HttpResolver {
    fn default() -> Self {
        Self {
            user_agent: Some(DEFAULT_USER_AGENT.to_string()),
            max_redirects: DEFAULT_MAX_REDIRECTS,
            max_body_size: DEFAULT_MAX_BODY_SIZE,
            timeout: Some(DEFAULT_TIMEOUT),
            allow_https_to_http: false,
            url_filter: None,
        }
    }
}

impl fmt::Debug for WasiP3HttpResolver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WasiP3HttpResolver")
            .field("user_agent", &self.user_agent)
            .field("max_redirects", &self.max_redirects)
            .field("max_body_size", &self.max_body_size)
            .field("timeout", &self.timeout)
            .field("allow_https_to_http", &self.allow_https_to_http)
            .field("url_filter", &self.url_filter.as_ref().map(|_| ".."))
            .finish()
    }
}

impl WasiP3HttpResolver {
    /// Create a new `WasiP3HttpResolver` with the default settings.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the `User-Agent` header sent with each request.
    pub fn with_user_agent(mut self, user_agent: impl Into<String>) -> Self {
        self.user_agent = Some(user_agent.into());
        self
    }

    /// Do not send a `User-Agent` header.
    pub fn without_user_agent(mut self) -> Self {
        self.user_agent = None;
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

    /// Set the maximum accepted response body size in bytes.
    ///
    /// Responses whose `Content-Length` or actual body exceeds this size are
    /// rejected and the resolver returns `None`.
    pub fn with_max_body_size(mut self, max_body_size: usize) -> Self {
        self.max_body_size = max_body_size;
        self
    }

    /// Set the connect, first-byte and between-bytes timeouts of each request.
    ///
    /// The timeouts are enforced by the WASI host. They bound each phase of a
    /// request rather than its total duration: a server that keeps sending
    /// data more often than `timeout` can still make a request take longer.
    /// If the host does not support a timeout, a warning is logged and the
    /// request is sent without it.
    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// Do not set any request timeouts; the host defaults apply.
    pub fn without_timeout(mut self) -> Self {
        self.timeout = None;
        self
    }

    /// Only request URLs for which `filter` returns `true`.
    ///
    /// The filter receives the parsed absolute URL of the initial request and
    /// of every redirect target. Returning `false` aborts the fetch. Prefer
    /// checking structured parts such as [`Url::scheme`] and [`Url::host_str`]
    /// over string prefixes, which are easy to bypass
    /// (e.g. `https://images.example.com.evil.net/`).
    ///
    /// ```
    /// use usvg_remote_resolvers::wasip3::WasiP3HttpResolver;
    ///
    /// let resolver = WasiP3HttpResolver::new().with_url_filter(|url| {
    ///     url.scheme() == "https" && url.host_str() == Some("images.example.com")
    /// });
    /// ```
    pub fn with_url_filter<F>(mut self, filter: F) -> Self
    where
        F: Fn(&Url) -> bool + Send + Sync + 'static,
    {
        self.url_filter = Some(Arc::new(filter));
        self
    }
}

impl HrefStringResolver<'_> for WasiP3HttpResolver {
    fn is_target(&self, href: &str) -> bool {
        parse_http_url(href).is_some()
    }

    fn get_image_kind(&self, href: &str, options: &usvg::Options) -> Option<usvg::ImageKind> {
        let url = parse_http_url(href)?;
        let (fetched, final_url) = self.fetch_blocking(url.clone())?;
        // Prefer the URL that actually served the body, which may differ from
        // `href` after redirects, but fall back to `href` when the final URL
        // has no recognizable extension (e.g. a signed storage URL).
        let final_url = Redacted(&final_url).to_string();
        let source = if crate::utils::ImageKindTypes::get_image_type(
            fetched.content_type.as_deref(),
            &final_url,
        )
        .is_some()
        {
            final_url
        } else {
            Redacted(&url).to_string()
        };
        crate::fetched_into_image_kind(&source, fetched, options)
    }
}

impl crate::HrefFetcher for WasiP3HttpResolver {
    /// Fetch the resource, blocking the current component task.
    ///
    /// The same calling-context requirement as image resolution applies: this
    /// must be called from an async-lifted export task.
    fn fetch(&self, href: &str) -> Option<crate::FetchedResource> {
        let Some(url) = parse_http_url(href) else {
            crate::utils::log_warn!("not a valid http/https URL");
            return None;
        };
        self.fetch_blocking(url).map(|(fetched, _)| fetched)
    }
}

/// Result of a single request: either a final response or a redirect target.
enum Step {
    Done(crate::FetchedResource),
    Redirect(Url),
}

impl WasiP3HttpResolver {
    /// Fetch `url`, returning the resource and the final URL after redirects.
    fn fetch_blocking(&self, url: Url) -> Option<(crate::FetchedResource, Url)> {
        wasip3::wit_bindgen::block_on(self.fetch_async(url))
    }

    async fn fetch_async(&self, mut url: Url) -> Option<(crate::FetchedResource, Url)> {
        let mut redirects = 0;
        loop {
            if let Some(filter) = &self.url_filter {
                if !filter(&url) {
                    crate::utils::log_warn!("URL '{}' rejected by the URL filter", Redacted(&url));
                    return None;
                }
            }
            match self.fetch_once(&url).await? {
                Step::Done(fetched) => return Some((fetched, url)),
                Step::Redirect(next) => {
                    if redirects >= self.max_redirects {
                        crate::utils::log_warn!(
                            "too many redirects for '{}' (limit {})",
                            Redacted(&url),
                            self.max_redirects
                        );
                        return None;
                    }
                    if !self.allow_https_to_http
                        && url.scheme() == "https"
                        && next.scheme() == "http"
                    {
                        crate::utils::log_warn!(
                            "rejected redirect from https to http ('{}' -> '{}')",
                            Redacted(&url),
                            Redacted(&next)
                        );
                        return None;
                    }
                    redirects += 1;
                    url = next;
                }
            }
        }
    }

    /// Build the `request-options` carrying the configured timeouts.
    fn request_options(&self) -> Option<wasip3::http::types::RequestOptions> {
        use wasip3::http::types::RequestOptions;

        let timeout = self.timeout?;
        let nanos = u64::try_from(timeout.as_nanos()).unwrap_or(u64::MAX);
        let options = RequestOptions::new();
        let results = [
            ("connect", options.set_connect_timeout(Some(nanos))),
            ("first-byte", options.set_first_byte_timeout(Some(nanos))),
            (
                "between-bytes",
                options.set_between_bytes_timeout(Some(nanos)),
            ),
        ];
        for (name, result) in results {
            if let Err(e) = result {
                crate::utils::log_warn!("failed to set the WASIp3 {} timeout: {:?}", name, e);
            }
        }
        Some(options)
    }

    async fn fetch_once(&self, url: &Url) -> Option<Step> {
        use wasip3::http::client;
        use wasip3::http::types::{ErrorCode, Fields, Method, Request, Response, Scheme};
        use wasip3::wit_bindgen::StreamResult;
        use wasip3::wit_future;

        let target = RequestTarget::from_url(url);
        let scheme = if target.https {
            Scheme::Https
        } else {
            Scheme::Http
        };

        let mut header_list = vec![("accept".to_string(), b"image/*,*/*;q=0.8".to_vec())];
        if let Some(ua) = &self.user_agent {
            header_list.push(("user-agent".to_string(), ua.as_bytes().to_vec()));
        }
        if let Some(auth) = basic_auth(url) {
            header_list.push(("authorization".to_string(), auth.into_bytes()));
        }
        let headers = match Fields::from_list(&header_list) {
            Ok(headers) => headers,
            Err(e) => {
                crate::utils::log_warn!(
                    "failed to build request headers for '{}': {:?}",
                    Redacted(url),
                    e
                );
                return None;
            }
        };

        // GET has no body, so pass no contents stream: an (empty) stream would
        // make the host send a body of unknown length (e.g. chunked encoding).
        // WASIp3 still requires a trailers future.
        let (_, trailers_rx) = wit_future::new(|| Ok(None));
        let (request, _transmit_result) =
            Request::new(headers, None, trailers_rx, self.request_options());
        let configured = request.set_method(&Method::Get).is_ok()
            && request.set_scheme(Some(&scheme)).is_ok()
            && request.set_authority(Some(&target.authority)).is_ok()
            && request
                .set_path_with_query(Some(&target.path_with_query))
                .is_ok();
        if !configured {
            crate::utils::log_warn!("failed to build WASIp3 request for '{}'", Redacted(url));
            return None;
        }

        let response = match client::send(request).await {
            Ok(response) => response,
            Err(e) => {
                crate::utils::log_warn!(
                    "WASIp3 HTTP request failed for '{}': {:?}",
                    Redacted(url),
                    e
                );
                return None;
            }
        };

        let status = response.get_status_code();
        let headers = response.get_headers();
        let header_str = |name: &str| {
            headers
                .get(name)
                .into_iter()
                .next()
                .and_then(|v| String::from_utf8(v).ok())
        };

        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let Some(location) = header_str("location") else {
                crate::utils::log_warn!(
                    "redirect ({}) without Location header for '{}'",
                    status,
                    Redacted(url)
                );
                return None;
            };
            let Some(next) = resolve_redirect(url, &location) else {
                crate::utils::log_warn!("invalid redirect Location for '{}'", Redacted(url));
                return None;
            };
            return Some(Step::Redirect(next));
        }

        if !(200..300).contains(&status) {
            crate::utils::log_warn!(
                "WASIp3 HTTP request for '{}' returned status {}",
                Redacted(url),
                status
            );
            return None;
        }

        let content_type = header_str("content-type");
        let content_length =
            header_str("content-length").and_then(|v| v.trim().parse::<u64>().ok());
        if content_length.is_some_and(|len| len > self.max_body_size as u64) {
            crate::utils::log_warn!(
                "response body for '{}' is too large ({:?} bytes, limit {})",
                Redacted(url),
                content_length,
                self.max_body_size
            );
            return None;
        }
        // Checked above: fits in `usize`.
        let content_length = content_length.map(|len| len as usize);

        let (mut stream, trailers) = Response::consume_body(response, wit_future::new(|| Ok(())).1);
        // `read` appends into the spare capacity of the buffer, so read directly
        // into `body` instead of allocating and copying a chunk per read.
        let mut body = Vec::with_capacity(initial_capacity(content_length, self.max_body_size));
        loop {
            if body.len() == body.capacity() {
                let target = next_capacity(body.len(), content_length, self.max_body_size);
                body.reserve_exact(target - body.len());
            }
            let (result, buf) = stream.read(body).await;
            body = buf;
            match result {
                StreamResult::Complete(_) => {
                    if body.len() > self.max_body_size {
                        crate::utils::log_warn!(
                            "response body for '{}' exceeds the limit of {} bytes",
                            Redacted(url),
                            self.max_body_size
                        );
                        return None;
                    }
                }
                StreamResult::Dropped => break,
                StreamResult::Cancelled => {
                    crate::utils::log_warn!(
                        "response body read was cancelled for '{}'",
                        Redacted(url)
                    );
                    return None;
                }
            }
        }

        match trailers.await {
            Ok(_) => {}
            Err(ErrorCode::HttpResponseIncomplete) => {
                crate::utils::log_warn!("response body was incomplete for '{}'", Redacted(url));
                return None;
            }
            Err(e) => {
                crate::utils::log_warn!(
                    "response trailers failed for '{}': {:?}",
                    Redacted(url),
                    e
                );
                return None;
            }
        }

        Some(Step::Done(crate::FetchedResource {
            content_type,
            body: Arc::new(body),
        }))
    }
}

/// Capacity of the body buffer before the first read.
///
/// One byte beyond `Content-Length` is reserved so that the final read, which
/// only observes the end of the stream, does not need to grow the buffer.
fn initial_capacity(content_length: Option<usize>, max_body_size: usize) -> usize {
    content_length
        .map_or(0, |len| len.saturating_add(1))
        .min(MAX_PREALLOC_SIZE)
        .min(max_body_size.saturating_add(1))
}

/// Capacity to grow a full body buffer of length `len` to.
///
/// The buffer grows geometrically, but never past `Content-Length + 1` while
/// the body is within the advertised length, and never past
/// `max_body_size + 1`, so a single read cannot overshoot the size limit by
/// more than one byte. Requires `len <= max_body_size`; the result is always
/// greater than `len`.
fn next_capacity(len: usize, content_length: Option<usize>, max_body_size: usize) -> usize {
    let mut target = len.saturating_mul(2).max(READ_CHUNK_SIZE);
    if let Some(expected) = content_length {
        if len <= expected {
            target = target.min(expected.saturating_add(1));
        }
    }
    target.min(max_body_size.saturating_add(1))
}

/// Parse `href` as an absolute `http`/`https` URL, without the fragment.
///
/// This is the single place the scheme of a requested URL is checked; redirect
/// targets are checked by [`resolve_redirect`] with the same helper.
fn parse_http_url(href: &str) -> Option<Url> {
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

/// Displays a URL with its user info removed.
struct Redacted<'a>(&'a Url);

impl fmt::Display for Redacted<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.0.username().is_empty() && self.0.password().is_none() {
            return f.write_str(self.0.as_str());
        }
        let mut url = self.0.clone();
        // Only fails for URLs that cannot have user info, which have none.
        let _ = url.set_username("");
        let _ = url.set_password(None);
        f.write_str(url.as_str())
    }
}

/// The parts of a URL that make up a WASIp3 request target.
#[derive(Debug, PartialEq)]
struct RequestTarget {
    https: bool,
    authority: String,
    path_with_query: String,
}

impl RequestTarget {
    /// Split an `http`/`https` URL (see [`parse_http_url`]) into scheme,
    /// authority and path with query. User info and the fragment are not
    /// part of the target; user info is sent by [`basic_auth`] instead.
    fn from_url(url: &Url) -> Self {
        // `host_str` keeps the brackets of IPv6 addresses. `http`/`https`
        // URLs always have a host.
        let host = url.host_str().unwrap_or_default();
        let authority = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        };
        let mut path_with_query = url.path().to_string();
        if let Some(query) = url.query() {
            path_with_query.push('?');
            path_with_query.push_str(query);
        }
        Self {
            https: url.scheme() == "https",
            authority,
            path_with_query,
        }
    }
}

/// Build a `Basic` `Authorization` header value from the user info of `url`,
/// matching the behavior of `reqwest`.
fn basic_auth(url: &Url) -> Option<String> {
    use percent_encoding::percent_decode_str;

    if url.username().is_empty() && url.password().is_none() {
        return None;
    }
    let mut credentials: Vec<u8> = percent_decode_str(url.username()).collect();
    credentials.push(b':');
    if let Some(password) = url.password() {
        credentials.extend(percent_decode_str(password));
    }
    Some(format!("Basic {}", base64_encode(&credentials)))
}

/// Standard base64 encoding with padding.
fn base64_encode(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let n = (u32::from(chunk[0]) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        out.push(TABLE[(n >> 18) as usize & 63] as char);
        out.push(TABLE[(n >> 12) as usize & 63] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[n as usize & 63] as char
        } else {
            '='
        });
    }
    out
}

/// Resolve a `Location` header value against the URL of the request that
/// produced it. Only `http`/`https` targets are accepted; the fragment is dropped.
fn resolve_redirect(base: &Url, location: &str) -> Option<Url> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn r(base: &str, loc: &str) -> String {
        resolve_redirect(&Url::parse(base).unwrap(), loc)
            .unwrap()
            .to_string()
    }

    fn target(url: &str) -> RequestTarget {
        RequestTarget::from_url(&parse_http_url(url).unwrap())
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
        assert!(parse_http_url("file:///etc/passwd").is_none());
        assert!(parse_http_url("data:image/png;base64,AAAA").is_none());
        assert!(parse_http_url("relative/x.png").is_none());
    }

    #[test]
    fn target_basic() {
        assert_eq!(
            target("https://user:pw@a.example:8443/x/y.png?q=1#frag"),
            RequestTarget {
                https: true,
                authority: "a.example:8443".into(),
                path_with_query: "/x/y.png?q=1".into(),
            }
        );
        assert_eq!(
            target("http://a.example:80"),
            RequestTarget {
                https: false,
                authority: "a.example".into(),
                path_with_query: "/".into(),
            }
        );
    }

    #[test]
    fn target_ipv6() {
        assert_eq!(target("http://[::1]:8080/a.png").authority, "[::1]:8080");
    }

    #[test]
    fn target_encodes_href() {
        assert_eq!(
            target("https://例え.jp/my image/画像.png").path_with_query,
            "/my%20image/%E7%94%BB%E5%83%8F.png"
        );
        assert_eq!(target("https://例え.jp/").authority, "xn--r8jz45g.jp");
    }

    #[test]
    fn base64() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn basic_auth_from_userinfo() {
        let auth = |u: &str| basic_auth(&Url::parse(u).unwrap());
        assert_eq!(auth("https://a.example/"), None);
        assert_eq!(
            auth("https://Aladdin:open%20sesame@a.example/").as_deref(),
            Some("Basic QWxhZGRpbjpvcGVuIHNlc2FtZQ==")
        );
        assert_eq!(
            auth("https://user@a.example/").as_deref(),
            Some("Basic dXNlcjo=")
        );
    }

    #[test]
    fn redacted_hides_userinfo() {
        let url = Url::parse("https://user:secret@a.example/x.png").unwrap();
        assert_eq!(Redacted(&url).to_string(), "https://a.example/x.png");
        let url = Url::parse("https://a.example/x.png").unwrap();
        assert_eq!(Redacted(&url).to_string(), "https://a.example/x.png");
    }

    #[test]
    fn initial_capacity_is_bounded() {
        let max = DEFAULT_MAX_BODY_SIZE;
        assert_eq!(initial_capacity(None, max), 0);
        assert_eq!(initial_capacity(Some(100), max), 101);
        assert_eq!(initial_capacity(Some(max), max), MAX_PREALLOC_SIZE);
        assert_eq!(initial_capacity(Some(10), 5), 6);
    }

    #[test]
    fn next_capacity_never_exceeds_limit() {
        let max = 100_000;
        // Unknown length: geometric growth capped at max + 1.
        assert_eq!(next_capacity(0, None, max), READ_CHUNK_SIZE);
        assert_eq!(next_capacity(40_000, None, max), 80_000);
        assert_eq!(next_capacity(80_000, None, max), max + 1);
        // Known length: grow to exactly Content-Length + 1.
        assert_eq!(next_capacity(40_000, Some(50_000), max), 50_001);
        // Body longer than advertised: keep growing up to the limit.
        assert_eq!(next_capacity(50_001, Some(50_000), max), max + 1);
        // Always makes progress.
        for len in [0, 1, 5, max - 1, max] {
            for cl in [None, Some(0), Some(len), Some(max)] {
                let next = next_capacity(len, cl, max);
                assert!(next > len && next <= max + 1, "len={len} cl={cl:?}");
            }
        }
    }
}
