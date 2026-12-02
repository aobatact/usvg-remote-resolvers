use crate::HrefStringResolver;
use std::fmt;
use std::sync::Arc;
use url::Url;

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
/// # Redirects, `User-Agent` and limits
///
/// Redirect responses (301, 302, 303, 307 and 308) are followed up to
/// [`DEFAULT_MAX_REDIRECTS`] times by default; see
/// [`with_max_redirects`](Self::with_max_redirects). A `User-Agent` of
/// [`DEFAULT_USER_AGENT`] is sent by default; see
/// [`with_user_agent`](Self::with_user_agent) and
/// [`without_user_agent`](Self::without_user_agent). Response bodies larger
/// than [`DEFAULT_MAX_BODY_SIZE`] are rejected; see
/// [`with_max_body_size`](Self::with_max_body_size).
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
    url_filter: Option<Arc<UrlFilter>>,
}

type UrlFilter = dyn Fn(&str) -> bool + Send + Sync;

/// The default `User-Agent` sent by [`WasiP3HttpResolver`].
pub const DEFAULT_USER_AGENT: &str =
    concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

/// The default maximum number of redirects followed by [`WasiP3HttpResolver`].
pub const DEFAULT_MAX_REDIRECTS: usize = 10;

/// The default maximum response body size (64 MiB) accepted by [`WasiP3HttpResolver`].
pub const DEFAULT_MAX_BODY_SIZE: usize = 64 * 1024 * 1024;

/// Minimum free space reserved in the body buffer before each read.
const READ_CHUNK_SIZE: usize = 16 * 1024;

impl Default for WasiP3HttpResolver {
    fn default() -> Self {
        Self {
            user_agent: Some(DEFAULT_USER_AGENT.to_string()),
            max_redirects: DEFAULT_MAX_REDIRECTS,
            max_body_size: DEFAULT_MAX_BODY_SIZE,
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

    /// Set the maximum accepted response body size in bytes.
    ///
    /// Responses whose `Content-Length` or actual body exceeds this size are
    /// rejected and the resolver returns `None`.
    pub fn with_max_body_size(mut self, max_body_size: usize) -> Self {
        self.max_body_size = max_body_size;
        self
    }

    /// Only request URLs for which `filter` returns `true`.
    ///
    /// The filter receives the normalized absolute URL (e.g.
    /// `https://example.com/a%20b.png`) of the initial request and of every
    /// redirect target. Returning `false` aborts the fetch.
    ///
    /// ```
    /// use usvg_remote_resolvers::wasip3::WasiP3HttpResolver;
    ///
    /// let resolver = WasiP3HttpResolver::new()
    ///     .with_url_filter(|url| url.starts_with("https://images.example.com/"));
    /// ```
    pub fn with_url_filter<F>(mut self, filter: F) -> Self
    where
        F: Fn(&str) -> bool + Send + Sync + 'static,
    {
        self.url_filter = Some(Arc::new(filter));
        self
    }
}

impl HrefStringResolver<'_> for WasiP3HttpResolver {
    fn is_target(&self, href: &str) -> bool {
        crate::utils::is_remote_url(href)
    }

    fn get_image_kind(&self, href: &str, options: &usvg::Options) -> Option<usvg::ImageKind> {
        let (fetched, final_url) = self.fetch_blocking(href)?;
        // Detect the image type from the URL that actually served the body,
        // which may differ from `href` after redirects.
        crate::fetched_into_image_kind(final_url.as_str(), fetched, options)
    }
}

impl crate::HrefFetcher for WasiP3HttpResolver {
    /// Fetch the resource, blocking the current component task.
    ///
    /// The same calling-context requirement as image resolution applies: this
    /// must be called from an async-lifted export task.
    fn fetch(&self, href: &str) -> Option<crate::FetchedResource> {
        self.fetch_blocking(href).map(|(fetched, _)| fetched)
    }
}

/// Result of a single request: either a final response or a redirect target.
enum Step {
    Done(crate::FetchedResource),
    Redirect(Url),
}

impl WasiP3HttpResolver {
    /// Fetch `href`, returning the resource and the final URL after redirects.
    fn fetch_blocking(&self, href: &str) -> Option<(crate::FetchedResource, Url)> {
        if !crate::utils::is_remote_url(href) {
            return None;
        }
        wasip3::wit_bindgen::block_on(self.fetch_async(href))
    }

    async fn fetch_async(&self, href: &str) -> Option<(crate::FetchedResource, Url)> {
        // `Url::parse` percent-encodes spaces and non-ASCII characters, the same
        // way the reqwest-based resolvers do.
        let mut url = match Url::parse(href) {
            Ok(mut url) => {
                url.set_fragment(None);
                url
            }
            Err(e) => {
                crate::utils::log_warn!("invalid URL '{}': {}", href, e);
                return None;
            }
        };
        let mut redirects = 0;
        loop {
            if let Some(filter) = &self.url_filter {
                if !filter(url.as_str()) {
                    crate::utils::log_warn!("URL '{}' rejected by the URL filter", url);
                    return None;
                }
            }
            match self.fetch_once(&url).await? {
                Step::Done(fetched) => return Some((fetched, url)),
                Step::Redirect(next) => {
                    if redirects >= self.max_redirects {
                        crate::utils::log_warn!(
                            "too many redirects for '{}' (limit {})",
                            href,
                            self.max_redirects
                        );
                        return None;
                    }
                    redirects += 1;
                    url = next;
                }
            }
        }
    }

    async fn fetch_once(&self, url: &Url) -> Option<Step> {
        use wasip3::http::client;
        use wasip3::http::types::{ErrorCode, Fields, Method, Request, Response, Scheme};
        use wasip3::wit_bindgen::StreamResult;
        use wasip3::wit_future;

        let Some(target) = RequestTarget::from_url(url) else {
            crate::utils::log_warn!("unsupported URL '{}'", url);
            return None;
        };
        let scheme = if target.https {
            Scheme::Https
        } else {
            Scheme::Http
        };

        let mut header_list = vec![("accept".to_string(), b"image/*,*/*;q=0.8".to_vec())];
        if let Some(ua) = &self.user_agent {
            header_list.push(("user-agent".to_string(), ua.as_bytes().to_vec()));
        }
        let headers = match Fields::from_list(&header_list) {
            Ok(headers) => headers,
            Err(e) => {
                crate::utils::log_warn!("failed to build request headers for '{}': {:?}", url, e);
                return None;
            }
        };

        // GET has no body, so pass no contents stream: an (empty) stream would
        // make the host send a body of unknown length (e.g. chunked encoding).
        // WASIp3 still requires a trailers future.
        let (_, trailers_rx) = wit_future::new(|| Ok(None));
        let (request, _transmit_result) = Request::new(headers, None, trailers_rx, None);
        let configured = request.set_method(&Method::Get).is_ok()
            && request.set_scheme(Some(&scheme)).is_ok()
            && request.set_authority(Some(&target.authority)).is_ok()
            && request
                .set_path_with_query(Some(&target.path_with_query))
                .is_ok();
        if !configured {
            crate::utils::log_warn!("failed to build WASIp3 request for '{}'", url);
            return None;
        }

        let response = match client::send(request).await {
            Ok(response) => response,
            Err(e) => {
                crate::utils::log_warn!("WASIp3 HTTP request failed for '{}': {:?}", url, e);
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
                    url
                );
                return None;
            };
            let Some(next) = resolve_redirect(url, &location) else {
                crate::utils::log_warn!("invalid redirect Location '{}' for '{}'", location, url);
                return None;
            };
            return Some(Step::Redirect(next));
        }

        if !(200..300).contains(&status) {
            crate::utils::log_warn!(
                "WASIp3 HTTP request for '{}' returned status {}",
                url,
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
                url,
                content_length,
                self.max_body_size
            );
            return None;
        }

        let (mut stream, trailers) = Response::consume_body(response, wit_future::new(|| Ok(())).1);
        // `read` appends into the spare capacity of the buffer, so read directly
        // into `body` instead of allocating and copying a chunk per read.
        let mut body = Vec::with_capacity(content_length.unwrap_or(0) as usize);
        loop {
            body.reserve(READ_CHUNK_SIZE);
            let (result, buf) = stream.read(body).await;
            body = buf;
            match result {
                StreamResult::Complete(_) => {
                    if body.len() > self.max_body_size {
                        crate::utils::log_warn!(
                            "response body for '{}' exceeds the limit of {} bytes",
                            url,
                            self.max_body_size
                        );
                        return None;
                    }
                }
                StreamResult::Dropped => break,
                StreamResult::Cancelled => {
                    crate::utils::log_warn!("response body read was cancelled for '{}'", url);
                    return None;
                }
            }
        }

        match trailers.await {
            Ok(_) => {}
            Err(ErrorCode::HttpResponseIncomplete) => {
                crate::utils::log_warn!("response body was incomplete for '{}'", url);
                return None;
            }
            Err(e) => {
                crate::utils::log_warn!("response trailers failed for '{}': {:?}", url, e);
                return None;
            }
        }

        Some(Step::Done(crate::FetchedResource {
            content_type,
            body: Arc::new(body),
        }))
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
    /// Split an `http`/`https` URL into scheme, authority and path with query.
    /// User info and the fragment are not sent.
    fn from_url(url: &Url) -> Option<Self> {
        let https = match url.scheme() {
            "http" => false,
            "https" => true,
            _ => return None,
        };
        // `host_str` keeps the brackets of IPv6 addresses.
        let host = url.host_str()?;
        let authority = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_string(),
        };
        let mut path_with_query = url.path().to_string();
        if let Some(query) = url.query() {
            path_with_query.push('?');
            path_with_query.push_str(query);
        }
        Some(Self {
            https,
            authority,
            path_with_query,
        })
    }
}

/// Resolve a `Location` header value against the URL of the request that
/// produced it. Only `http`/`https` targets are accepted; the fragment is dropped.
fn resolve_redirect(base: &Url, location: &str) -> Option<Url> {
    let location = location.trim();
    if location.is_empty() {
        return None;
    }
    let mut next = base.join(location).ok()?;
    if !matches!(next.scheme(), "http" | "https") {
        return None;
    }
    next.set_fragment(None);
    Some(next)
}

#[cfg(test)]
mod tests {
    use super::{resolve_redirect, RequestTarget, Url};

    fn r(base: &str, loc: &str) -> String {
        resolve_redirect(&Url::parse(base).unwrap(), loc)
            .unwrap()
            .to_string()
    }

    fn target(url: &str) -> RequestTarget {
        RequestTarget::from_url(&Url::parse(url).unwrap()).unwrap()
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
}
