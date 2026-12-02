use crate::HrefStringResolver;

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
/// # Redirects and `User-Agent`
///
/// Redirect responses (301, 302, 303, 307 and 308) are followed up to
/// [`DEFAULT_MAX_REDIRECTS`] times by default; see
/// [`with_max_redirects`](Self::with_max_redirects). A `User-Agent` of
/// [`DEFAULT_USER_AGENT`] is sent by default; see
/// [`with_user_agent`](Self::with_user_agent) and
/// [`without_user_agent`](Self::without_user_agent).
#[derive(Debug, Clone)]
pub struct WasiP3HttpResolver {
    user_agent: Option<String>,
    max_redirects: usize,
}

/// The default `User-Agent` sent by [`WasiP3HttpResolver`].
pub const DEFAULT_USER_AGENT: &str =
    concat!(env!("CARGO_PKG_NAME"), "/", env!("CARGO_PKG_VERSION"));

/// The default maximum number of redirects followed by [`WasiP3HttpResolver`].
pub const DEFAULT_MAX_REDIRECTS: usize = 10;

impl Default for WasiP3HttpResolver {
    fn default() -> Self {
        Self {
            user_agent: Some(DEFAULT_USER_AGENT.to_string()),
            max_redirects: DEFAULT_MAX_REDIRECTS,
        }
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
}

impl HrefStringResolver<'_> for WasiP3HttpResolver {
    fn is_target(&self, href: &str) -> bool {
        crate::utils::is_remote_url(href)
    }

    fn get_image_kind(&self, href: &str, options: &usvg::Options) -> Option<usvg::ImageKind> {
        let (image_type, body) = wasip3::wit_bindgen::block_on(self.fetch(href))?;
        image_type.into_image_kind(body.into(), options)
    }
}

/// Result of a single request: either a final response or a redirect target.
enum Step {
    Done(crate::utils::ImageKindTypes, Vec<u8>),
    Redirect(http::Uri),
}

impl WasiP3HttpResolver {
    async fn fetch(&self, href: &str) -> Option<(crate::utils::ImageKindTypes, Vec<u8>)> {
        let mut uri = match href.parse::<http::Uri>() {
            Ok(uri) => uri,
            Err(e) => {
                crate::utils::log_warn!("invalid URI '{}': {}", href, e);
                return None;
            }
        };
        let mut redirects = 0;
        loop {
            match self.fetch_once(href, &uri).await? {
                Step::Done(image_type, body) => return Some((image_type, body)),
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
                    uri = next;
                }
            }
        }
    }

    async fn fetch_once(&self, href: &str, uri: &http::Uri) -> Option<Step> {
        use wasip3::http::client;
        use wasip3::http::types::{ErrorCode, Fields, Method, Request, Scheme};
        use wasip3::http_compat::IncomingMessage;
        use wasip3::{wit_future, wit_stream};

        let scheme = match uri.scheme_str() {
            Some("http") => Scheme::Http,
            Some("https") => Scheme::Https,
            Some(other) => {
                crate::utils::log_warn!("unsupported URI scheme for '{}': {}", uri, other);
                return None;
            }
            None => {
                crate::utils::log_warn!("missing URI scheme for '{}'", uri);
                return None;
            }
        };

        let Some(authority) = uri.authority().map(|a| a.as_str()) else {
            crate::utils::log_warn!("missing URI authority for '{}'", uri);
            return None;
        };

        let path_with_query = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");

        let mut header_list = vec![("accept".to_string(), b"image/*,*/*;q=0.8".to_vec())];
        if let Some(ua) = &self.user_agent {
            header_list.push(("user-agent".to_string(), ua.as_bytes().to_vec()));
        }
        let headers = match Fields::from_list(&header_list) {
            Ok(headers) => headers,
            Err(e) => {
                crate::utils::log_warn!(
                    "failed to construct WASIp3 request headers for '{}': {:?}",
                    href,
                    e
                );
                return None;
            }
        };

        // GET has an empty body. WASIp3 still requires a trailers/result future for
        // the request body state machine.
        let (body_tx, body_rx) = wit_stream::new::<u8>();
        drop(body_tx);
        let (trailers_tx, trailers_rx) = wit_future::new(|| Ok(None));
        drop(trailers_tx);

        let (request, _transmit_result) = Request::new(headers, Some(body_rx), trailers_rx, None);
        if request.set_method(&Method::Get).is_err() {
            crate::utils::log_warn!("failed to set WASIp3 request method for '{}'", uri);
            return None;
        }
        if request.set_scheme(Some(&scheme)).is_err() {
            crate::utils::log_warn!("failed to set WASIp3 request scheme for '{}'", uri);
            return None;
        }
        if request.set_authority(Some(authority)).is_err() {
            crate::utils::log_warn!("failed to set WASIp3 request authority for '{}'", uri);
            return None;
        }
        if request.set_path_with_query(Some(path_with_query)).is_err() {
            crate::utils::log_warn!(
                "failed to set WASIp3 request path/query for '{}': {}",
                uri,
                path_with_query
            );
            return None;
        }

        let response = match client::send(request).await {
            Ok(response) => response,
            Err(e) => {
                crate::utils::log_warn!("WASIp3 HTTP request failed for '{}': {:?}", uri, e);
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
                    uri
                );
                return None;
            };
            let Some(next) = resolve_location(uri, &location) else {
                crate::utils::log_warn!("invalid redirect Location '{}' for '{}'", location, uri);
                return None;
            };
            return Some(Step::Redirect(next));
        }

        if !(200..300).contains(&status) {
            crate::utils::log_warn!(
                "WASIp3 HTTP request for '{}' returned status {}",
                uri,
                status
            );
            return None;
        }

        let content_type = header_str("content-type");
        // Use the final URL so that the extension fallback reflects the redirect target.
        let final_url = uri.to_string();
        let image_type =
            match crate::utils::ImageKindTypes::get_image_type(content_type.as_deref(), &final_url)
            {
                Some(t) => t,
                None => {
                    crate::utils::log_warn!(
                        "unsupported image type for '{}' (content-type: {:?})",
                        uri,
                        content_type
                    );
                    return None;
                }
            };

        let (mut stream, trailers) =
            IncomingMessage::consume_body(response, wit_future::new(|| Ok(())).1);
        let mut body = Vec::new();
        loop {
            let (result, chunk) = stream.read(Vec::with_capacity(16 * 1024)).await;
            match result {
                wasip3::wit_bindgen::StreamResult::Complete(_) => body.extend_from_slice(&chunk),
                wasip3::wit_bindgen::StreamResult::Dropped => break,
                wasip3::wit_bindgen::StreamResult::Cancelled => {
                    crate::utils::log_warn!(
                        "WASIp3 HTTP response body read was cancelled for '{}'",
                        uri
                    );
                    return None;
                }
            }
        }

        match trailers.await {
            Ok(_) => {}
            Err(ErrorCode::HttpResponseIncomplete) => {
                crate::utils::log_warn!("WASIp3 HTTP response body was incomplete for '{}'", uri);
                return None;
            }
            Err(e) => {
                crate::utils::log_warn!(
                    "WASIp3 HTTP response trailers failed for '{}': {:?}",
                    uri,
                    e
                );
                return None;
            }
        }

        Some(Step::Done(image_type, body))
    }
}

/// Resolve a `Location` header value against the URI of the request that
/// produced it (RFC 3986 reference resolution, without dot-segment removal).
fn resolve_location(base: &http::Uri, location: &str) -> Option<http::Uri> {
    let location = location.trim();
    if location.is_empty() {
        return None;
    }
    // Absolute URI.
    if let Ok(uri) = location.parse::<http::Uri>() {
        if uri.scheme().is_some() && uri.authority().is_some() {
            return Some(uri);
        }
    }
    let scheme = base.scheme_str()?;
    let authority = base.authority()?.as_str();
    let resolved = if let Some(rest) = location.strip_prefix("//") {
        // Scheme-relative.
        format!("{scheme}://{rest}")
    } else if location.starts_with('/') {
        // Absolute path.
        format!("{scheme}://{authority}{location}")
    } else if location.starts_with('?') {
        // Query only: keep the base path.
        format!("{scheme}://{authority}{}{location}", base.path())
    } else {
        // Relative path: replace the last segment of the base path.
        let path = base.path();
        let dir = &path[..path.rfind('/').map_or(0, |i| i + 1)];
        let dir = if dir.is_empty() { "/" } else { dir };
        format!("{scheme}://{authority}{dir}{location}")
    };
    resolved.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::resolve_location;

    fn r(base: &str, loc: &str) -> String {
        resolve_location(&base.parse().unwrap(), loc)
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
    }

    #[test]
    fn resolve_query_only() {
        assert_eq!(
            r("https://a.example/x/y.png?a=1", "?b=2"),
            "https://a.example/x/y.png?b=2"
        );
    }

    #[test]
    fn resolve_empty_is_none() {
        assert!(resolve_location(&"https://a.example/".parse().unwrap(), " ").is_none());
    }
}
