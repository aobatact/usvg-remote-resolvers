use super::HrefStringResolver;

/// Blocking Reqwest resolver.
///
/// This resolver uses `reqwest::blocking::Client` to fetch images.
/// Cannot be used inside async context.
/// If you want to use it inside async context, use [`ReqwestResolver`](`crate::reqwest::ReqwestResolver`) instead.
#[derive(Debug, Default, Clone)]
pub struct BlockingReqwestResolver {
    client: reqwest::blocking::Client,
}

impl BlockingReqwestResolver {
    /// Create a new `BlockingReqwestResolver` with the given [`Client`](`reqwest::blocking::Client`).
    pub fn new(client: reqwest::blocking::Client) -> Self {
        Self { client }
    }

    /// Get the underlying [`Client`](`reqwest::blocking::Client`) of this resolver.
    pub fn client(&self) -> &reqwest::blocking::Client {
        &self.client
    }
}

impl From<reqwest::blocking::Client> for BlockingReqwestResolver {
    fn from(client: reqwest::blocking::Client) -> Self {
        Self { client }
    }
}

impl crate::HrefFetcher for BlockingReqwestResolver {
    fn fetch(&self, href: &str) -> Option<crate::FetchedResource> {
        if !crate::utils::is_remote_url(href) {
            return None;
        }
        let resp = match self.client.get(href).send() {
            Ok(resp) => resp,
            Err(e) => {
                crate::utils::log_warn!("failed to fetch '{}': {}", href, e);
                return None;
            }
        };
        if !resp.status().is_success() {
            crate::utils::log_warn!("failed to fetch '{}': status {}", href, resp.status());
            return None;
        }
        let content_type = crate::utils::content_type_of(resp.headers());
        match resp.bytes() {
            Ok(b) => Some(crate::FetchedResource {
                content_type,
                body: std::sync::Arc::new(b.to_vec()),
            }),
            Err(e) => {
                crate::utils::log_warn!("failed to read response body for '{}': {}", href, e);
                None
            }
        }
    }
}

impl HrefStringResolver<'_> for BlockingReqwestResolver {
    fn is_target(&self, href: &str) -> bool {
        crate::utils::is_remote_url(href)
    }
    fn get_image_kind(&self, href: &str, options: &usvg::Options) -> Option<usvg::ImageKind> {
        let fetched = crate::HrefFetcher::fetch(self, href)?;
        crate::fetched_into_image_kind(href, fetched, options)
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
}
