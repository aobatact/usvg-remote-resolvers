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
/// # Limitations
///
/// - Redirects (3xx) are not followed; only 2xx responses are accepted.
/// - No `User-Agent` header is sent, so some servers may reject the request.
#[derive(Debug, Default, Clone, Copy)]
pub struct WasiP3HttpResolver;

impl WasiP3HttpResolver {
    /// Create a new `WasiP3HttpResolver`.
    pub fn new() -> Self {
        Self
    }
}

impl HrefStringResolver<'_> for WasiP3HttpResolver {
    fn is_target(&self, href: &str) -> bool {
        crate::utils::is_remote_url(href)
    }

    fn get_image_kind(&self, href: &str, options: &usvg::Options) -> Option<usvg::ImageKind> {
        let (image_type, body) = wasip3::wit_bindgen::block_on(fetch(href))?;
        image_type.into_image_kind(body.into(), options)
    }
}

async fn fetch(href: &str) -> Option<(crate::utils::ImageKindTypes, Vec<u8>)> {
    use wasip3::http::client;
    use wasip3::http::types::{ErrorCode, Fields, Method, Request, Scheme};
    use wasip3::http_compat::IncomingMessage;
    use wasip3::{wit_future, wit_stream};

    let uri = match href.parse::<http::Uri>() {
        Ok(uri) => uri,
        Err(e) => {
            crate::utils::log_warn!("invalid URI '{}': {}", href, e);
            return None;
        }
    };

    let scheme = match uri.scheme_str() {
        Some("http") => Scheme::Http,
        Some("https") => Scheme::Https,
        Some(other) => {
            crate::utils::log_warn!("unsupported URI scheme for '{}': {}", href, other);
            return None;
        }
        None => {
            crate::utils::log_warn!("missing URI scheme for '{}'", href);
            return None;
        }
    };

    let Some(authority) = uri.authority().map(|a| a.as_str()) else {
        crate::utils::log_warn!("missing URI authority for '{}'", href);
        return None;
    };

    let path_with_query = uri.path_and_query().map(|pq| pq.as_str()).unwrap_or("/");
    let headers = match Fields::from_list(&[("accept".to_string(), b"image/*,*/*;q=0.8".to_vec())])
    {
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
        crate::utils::log_warn!("failed to set WASIp3 request method for '{}'", href);
        return None;
    }
    if request.set_scheme(Some(&scheme)).is_err() {
        crate::utils::log_warn!("failed to set WASIp3 request scheme for '{}'", href);
        return None;
    }
    if request.set_authority(Some(authority)).is_err() {
        crate::utils::log_warn!("failed to set WASIp3 request authority for '{}'", href);
        return None;
    }
    if request.set_path_with_query(Some(path_with_query)).is_err() {
        crate::utils::log_warn!(
            "failed to set WASIp3 request path/query for '{}': {}",
            href,
            path_with_query
        );
        return None;
    }

    let response = match client::send(request).await {
        Ok(response) => response,
        Err(e) => {
            crate::utils::log_warn!("WASIp3 HTTP request failed for '{}': {:?}", href, e);
            return None;
        }
    };

    let status = response.get_status_code();
    if !(200..300).contains(&status) {
        crate::utils::log_warn!(
            "WASIp3 HTTP request for '{}' returned status {}",
            href,
            status
        );
        return None;
    }

    let headers = response.get_headers();
    let content_type = headers
        .get("content-type")
        .into_iter()
        .next()
        .and_then(|v| String::from_utf8(v).ok());
    let image_type =
        match crate::utils::ImageKindTypes::get_image_type(content_type.as_deref(), href) {
            Some(t) => t,
            None => {
                crate::utils::log_warn!(
                    "unsupported image type for '{}' (content-type: {:?})",
                    href,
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
                    href
                );
                return None;
            }
        }
    }

    match trailers.await {
        Ok(_) => {}
        Err(ErrorCode::HttpResponseIncomplete) => {
            crate::utils::log_warn!("WASIp3 HTTP response body was incomplete for '{}'", href);
            return None;
        }
        Err(e) => {
            crate::utils::log_warn!(
                "WASIp3 HTTP response trailers failed for '{}': {:?}",
                href,
                e
            );
            return None;
        }
    }

    Some((image_type, body))
}
