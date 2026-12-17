//! Provides a way to resolve the `href` attribute of the `<image>` tag in the SVG for [`usvg`](`usvg`).
//!
//! # Example
//!
//! ```no_run
//! # #[cfg(all(feature = "reqwest_blocking", not(target_family = "wasm")))]
//! # {
//! use usvg::Options;
//! use usvg_remote_resolvers::{HrefStringResolver, reqwest_blocking::BlockingReqwestResolver};
//!
//! let resolver = BlockingReqwestResolver::default();
//! let mut options = Options::default();
//! resolver.set_into_options(&mut options);
//!
//! let tree = usvg::Tree::from_str(
//!     r#"<svg xmlns="http://www.w3.org/2000/svg">
//!         <image href="https://example.com/sample.png" />
//!     </svg>"#,
//!     &options,
//! ).unwrap();
//!
//! let mut pixmap = resvg::tiny_skia::Pixmap::new(200, 200).unwrap();
//! resvg::render(
//!     &tree,
//!     resvg::tiny_skia::Transform::identity(),
//!     &mut pixmap.as_mut(),
//! );
//! # }
//! ```
//!
//! # Feature Flags
//!
//! - `reqwest`: Enable the `reqwest` resolver.
//! - `reqwest_blocking`: Enable the `reqwest_blocking` resolver.
//! - `rustls-tls` (default): Use rustls (with the webpki root certificates) as the TLS backend of
//!   the reqwest-based resolvers.
//! - `native-tls`: Use the platform's native TLS library instead.
//!
//! The reqwest-based resolvers need one of the TLS features to fetch `https://` URLs. With
//! `default-features = false`, enable `rustls-tls` or `native-tls` explicitly.
//! - `wasip3`: Enable the [`wasip3::WasiP3HttpResolver`], which fetches images through the
//!   WASIp3 `wasi:http/client` interface (for `wasm32-wasip2` components; must be called
//!   from an async export task).
//!
//! # Fetching raw bytes
//!
//! Resolvers also implement [`HrefFetcher`], which returns the raw bytes of a resource
//! without interpreting it as an image. This is useful for loading other resources such as
//! fonts with the same transport (and cache) as images.
//!
use std::path::{Path, PathBuf};
use std::sync::Arc;

use usvg::{ImageHrefStringResolverFn, ImageKind, Options};

#[cfg(any(
    feature = "reqwest",
    feature = "reqwest_blocking",
    feature = "reqwest_http_cache"
))]
pub mod http;
#[cfg(feature = "reqwest")]
pub mod reqwest;
#[cfg(feature = "reqwest_blocking")]
pub mod reqwest_blocking;
#[cfg(feature = "reqwest_http_cache")]
pub mod reqwest_http_cache;
#[cfg(feature = "s3")]
pub mod s3;
#[cfg(any(
    feature = "reqwest",
    feature = "reqwest_blocking",
    feature = "reqwest_http_cache",
    feature = "wasip3"
))]
mod url_util;
mod utils;
#[cfg(feature = "wasip3")]
pub mod wasip3;

/// A resource fetched by a [`HrefFetcher`] as raw bytes.
#[derive(Debug, Clone)]
pub struct FetchedResource {
    /// The content type reported by the source (e.g. HTTP `Content-Type`), if any.
    pub content_type: Option<String>,
    /// The raw body bytes.
    pub body: Arc<Vec<u8>>,
}

/// Fetches the raw bytes referenced by an `href`, without interpreting them as an image.
///
/// Use this to load non-image resources (e.g. font files) with the same transport and cache
/// as image resolution.
///
/// ```
/// use usvg_remote_resolvers::{FileResolver, HrefFetcher};
///
/// let fetcher = FileResolver::new();
/// let path = std::path::Path::new("./test_data/gray.png").canonicalize().unwrap();
/// let fetched = fetcher.fetch(&format!("file://{}", path.display())).unwrap();
/// assert!(!fetched.body.is_empty());
/// ```
pub trait HrefFetcher: Send + Sync {
    /// Fetch the resource at `href`.
    /// Returns `None` if the `href` is not handled by this fetcher or fetching fails.
    fn fetch(&self, href: &str) -> Option<FetchedResource>;
}

/// Convert fetched bytes into an [`ImageKind`](`usvg::ImageKind`),
/// detecting the image type from the content type or the extension of `href`.
#[allow(dead_code)] // used only by network resolvers (feature-gated)
pub(crate) fn fetched_into_image_kind(
    href: &str,
    fetched: FetchedResource,
    options: &Options,
) -> Option<ImageKind> {
    let Some(image_type) =
        crate::utils::ImageKindTypes::get_image_type(fetched.content_type.as_deref(), href)
    else {
        crate::utils::log_warn!(
            "unsupported image type for '{}' (content-type: {:?})",
            href,
            fetched.content_type
        );
        return None;
    };
    image_type.into_image_kind(fetched.body, options)
}

/// HrefStringResolver is a trait that is used to resolve the `href` attribute of the `<image>` tag.
/// It will be converted to [`ImageHrefResolver`](`usvg::ImageHrefResolver`) to be set in the [`Options`](`usvg::Options`).
pub trait HrefStringResolver<'a>: Send + Sync {
    /// Check if the `href` is the target of this resolver.
    /// If it return false, it will resolve to `None`.
    fn is_target(&self, href: &str) -> bool;
    /// This is where the logic for resolving the `href` is implemented.
    fn get_image_kind(&self, href: &str, options: &Options) -> Option<ImageKind>;
    /// Convert this resolver to put into [`ImageHrefResolver`](`usvg::ImageHrefResolver`).
    fn into_fn(self) -> ImageHrefStringResolverFn<'a>
    where
        Self: Sized + 'a,
    {
        Box::new(move |href, options| {
            if self.is_target(href) {
                let result = self.get_image_kind(href, options);
                if result.is_none() {
                    crate::utils::log_warn!(
                        "failed to resolve image href: '{}'",
                        crate::utils::RedactedHref(href)
                    );
                }
                result
            } else {
                crate::utils::log_warn!(
                    "image href '{}' is not a target for this resolver",
                    crate::utils::RedactedHref(href)
                );
                None
            }
        })
    }
    /// Set this resolver into the [`Options`](`usvg::Options`).
    ///
    /// ```
    /// use usvg::Options;
    /// use usvg_remote_resolvers::{DefaultResolver, HrefStringResolver};
    ///
    /// let resolver = DefaultResolver;
    /// let mut options = Options::default();
    /// resolver.set_into_options(&mut options);
    /// ```
    fn set_into_options(self, options: &mut Options<'a>)
    where
        Self: Sized + 'a,
    {
        options.image_href_resolver.resolve_string = self.into_fn();
    }
    /// Add a fallback to this resolver in case if the url is not the target of this resolver, or if
    /// it fails to resolve.
    fn with_fallback<T>(self, fallback: T) -> FallbackResolver<Self, T>
    where
        Self: Sized,
        T: HrefStringResolver<'a>,
    {
        FallbackResolver::new(self, fallback)
    }
}

/// Resolver using [`default_string_resolver`](`usvg::ImageHrefResolver::default_string_resolver`)
#[derive(Debug, Default, Clone, Copy)]
pub struct DefaultResolver;

impl<'a> HrefStringResolver<'a> for DefaultResolver {
    fn is_target(&self, _: &str) -> bool {
        true
    }
    fn get_image_kind(&self, href: &str, options: &Options) -> Option<ImageKind> {
        usvg::ImageHrefResolver::default_string_resolver()(href, options)
    }
    fn into_fn(self) -> ImageHrefStringResolverFn<'a> {
        usvg::ImageHrefResolver::default_string_resolver()
    }
}

/// Resolver for `file://` URLs.
///
/// Strips the `file://` scheme and delegates to [`default_string_resolver`](`usvg::ImageHrefResolver::default_string_resolver`)
/// for actual file loading and format detection.
///
/// Optionally restricts access to specific directories via [`allowed_dirs`](`FileResolver::allowed_dirs`).
/// When set, only paths that fall under one of the allowed directories (after canonicalization) will be resolved.
/// If no allowed directories are set, all `file://` paths are accepted.
///
/// Relative paths (`file://images/a.png`) are resolved like usvg does: against
/// [`Options::resources_dir`](usvg::Options::resources_dir) when resolving images, and against the
/// current directory in [`HrefFetcher::fetch`], which has no options. The checked, canonical
/// path is the one that is read.
///
/// `allowed_dirs` guards against SVGs that reference files outside the allowed directories. It
/// does not protect against someone who can modify the allowed directories while they are read
/// (e.g. by swapping a checked file for a symlink).
#[derive(Debug, Default, Clone)]
pub struct FileResolver {
    /// List of directories that are allowed to be accessed.
    /// If empty, all paths are allowed.
    pub allowed_dirs: Vec<PathBuf>,
}

impl FileResolver {
    /// Create a new `FileResolver` with no path restrictions.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a new `FileResolver` that only allows access to the given directories.
    pub fn with_allowed_dirs(allowed_dirs: Vec<PathBuf>) -> Self {
        Self { allowed_dirs }
    }

    fn strip_file_scheme(href: &str) -> Option<&str> {
        href.strip_prefix("file://")
    }

    /// Check `path` against [`allowed_dirs`](Self::allowed_dirs) and return the path to read.
    ///
    /// With no allowed directories, `path` is returned unchanged. Otherwise the canonical path
    /// is checked and returned, so that the path that is read is the one that was checked.
    fn checked_path(&self, path: &Path) -> Option<PathBuf> {
        if self.allowed_dirs.is_empty() {
            return Some(path.to_path_buf());
        }
        let Ok(canonical) = path.canonicalize() else {
            crate::utils::log_warn!("cannot resolve file path '{}'", path.display());
            return None;
        };
        let allowed = self.allowed_dirs.iter().any(|dir| {
            dir.canonicalize()
                .is_ok_and(|allowed| canonical.starts_with(&allowed))
        });
        if !allowed {
            crate::utils::log_warn!(
                "file path '{}' is not in the allowed directories",
                path.display()
            );
            return None;
        }
        Some(canonical)
    }

    /// The path to hand to usvg's default resolver for the `file://` `href`, if it is allowed.
    fn image_path(&self, href: &str, options: &Options) -> Option<String> {
        let path = Self::strip_file_scheme(href)?;
        if self.allowed_dirs.is_empty() {
            // usvg resolves it against `resources_dir` itself.
            return Some(path.to_string());
        }
        // Resolve the path the way usvg will, so that the checked file is the one that is read.
        // The result is absolute, so usvg does not join it with `resources_dir` again.
        let checked = self.checked_path(&options.get_abs_path(Path::new(path)))?;
        let Some(checked) = checked.to_str() else {
            crate::utils::log_warn!("file path '{}' is not valid UTF-8", checked.display());
            return None;
        };
        Some(checked.to_string())
    }
}

impl<'a> HrefStringResolver<'a> for FileResolver {
    fn is_target(&self, href: &str) -> bool {
        Self::strip_file_scheme(href).is_some()
    }
    fn get_image_kind(&self, href: &str, options: &Options) -> Option<ImageKind> {
        let path = self.image_path(href, options)?;
        usvg::ImageHrefResolver::default_string_resolver()(&path, options)
    }
    fn into_fn(self) -> ImageHrefStringResolverFn<'a> {
        let default = usvg::ImageHrefResolver::default_string_resolver();
        Box::new(move |href, options| {
            let path = self.image_path(href, options)?;
            default(&path, options)
        })
    }
}

impl HrefFetcher for FileResolver {
    fn fetch(&self, href: &str) -> Option<FetchedResource> {
        let path = self.checked_path(Path::new(Self::strip_file_scheme(href)?))?;
        match std::fs::read(&path) {
            Ok(body) => Some(FetchedResource {
                content_type: None,
                body: Arc::new(body),
            }),
            Err(e) => {
                crate::utils::log_warn!("failed to read '{}': {}", path.display(), e);
                None
            }
        }
    }
}

/// A resolver that tries the `primary` resolver first, and falls back to the `fallback` resolver
/// if the primary does not handle the `href` or fails to resolve it.
///
/// This can be created using [`HrefStringResolver::with_fallback`] or [`From`] tuple conversions.
///
/// ```
/// use usvg_remote_resolvers::{DefaultResolver, FallbackResolver};
///
/// // Using `with_fallback`
/// use usvg_remote_resolvers::HrefStringResolver;
/// let resolver = DefaultResolver.with_fallback(DefaultResolver);
///
/// // Using `From` tuple conversion
/// let resolver: FallbackResolver<_, _> = (DefaultResolver, DefaultResolver).into();
/// ```
#[derive(Debug, Default, Clone, Copy)]
pub struct FallbackResolver<T, U> {
    /// The resolver that is tried first.
    pub primary: T,
    /// The resolver that is used if the primary resolver does not handle the `href` or fails.
    pub fallback: U,
}

impl<T, U> FallbackResolver<T, U> {
    /// Create a new `FallbackResolver` with the given `primary` and `fallback` resolvers.
    pub fn new(primary: T, fallback: U) -> Self {
        Self { primary, fallback }
    }
}

impl<'a, T, U> HrefStringResolver<'a> for FallbackResolver<T, U>
where
    T: HrefStringResolver<'a>,
    U: HrefStringResolver<'a>,
{
    fn is_target(&self, href: &str) -> bool {
        self.primary.is_target(href) || self.fallback.is_target(href)
    }
    fn get_image_kind(&self, href: &str, options: &Options) -> Option<ImageKind> {
        self.primary
            .is_target(href)
            .then(|| self.primary.get_image_kind(href, options))
            .flatten()
            .or_else(|| {
                self.fallback
                    .is_target(href)
                    .then(|| self.fallback.get_image_kind(href, options))
                    .flatten()
            })
    }
}

impl<T, U> HrefFetcher for FallbackResolver<T, U>
where
    T: HrefFetcher,
    U: HrefFetcher,
{
    fn fetch(&self, href: &str) -> Option<FetchedResource> {
        self.primary
            .fetch(href)
            .or_else(|| self.fallback.fetch(href))
    }
}

impl<T, U> From<(T, U)> for FallbackResolver<T, U> {
    fn from((primary, fallback): (T, U)) -> Self {
        Self { primary, fallback }
    }
}
impl<T, U, V> From<(T, U, V)> for FallbackResolver<T, FallbackResolver<U, V>> {
    fn from((primary, secondary, tertiary): (T, U, V)) -> Self {
        Self {
            primary,
            fallback: (secondary, tertiary).into(),
        }
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use super::*;
    #[test]
    fn default_resolver() {
        let resolver = DefaultResolver;
        let mut options = Options::default();
        resolver.set_into_options(&mut options);

        let tree = usvg::Tree::from_str(
            r#"<svg xmlns="http://www.w3.org/2000/svg">
                <image href="./test_data/gray.png" />
            </svg>"#,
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
    fn file_resolver() {
        let abs_path = std::path::Path::new("./test_data/gray.png")
            .canonicalize()
            .unwrap();
        let file_url = format!("file://{}", abs_path.display());

        let resolver = FileResolver::new().with_fallback(DefaultResolver);
        let mut options = Options::default();
        resolver.set_into_options(&mut options);

        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg">
                <image href="{file_url}" />
            </svg>"#,
        );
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
    }

    #[test]
    fn file_resolver_is_target() {
        let resolver = FileResolver::new();
        assert!(resolver.is_target("file:///path/to/image.png"));
        assert!(!resolver.is_target("./relative/path.png"));
        assert!(!resolver.is_target("https://example.com/image.png"));
    }

    #[test]
    fn file_resolver_allowed_dirs() {
        let test_data_dir = std::path::Path::new("./test_data").canonicalize().unwrap();
        let abs_path = std::path::Path::new("./test_data/gray.png")
            .canonicalize()
            .unwrap();
        let file_url = format!("file://{}", abs_path.display());

        // Allowed dir includes test_data -> should resolve
        let resolver = FileResolver::with_allowed_dirs(vec![test_data_dir.clone()])
            .with_fallback(DefaultResolver);
        let mut options = Options::default();
        resolver.set_into_options(&mut options);

        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg">
                <image href="{file_url}" />
            </svg>"#,
        );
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
    }

    #[test]
    fn file_resolver_blocked_by_allowed_dirs() {
        let abs_path = std::path::Path::new("./test_data/gray.png")
            .canonicalize()
            .unwrap();
        let file_url = format!("file://{}", abs_path.display());

        // Allowed dir is /tmp -> test_data path should be blocked
        let resolver = FileResolver::with_allowed_dirs(vec![PathBuf::from("/tmp")])
            .with_fallback(DefaultResolver);
        let mut options = Options::default();
        resolver.set_into_options(&mut options);

        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg">
                <image href="{file_url}" />
            </svg>"#,
        );
        let tree = usvg::Tree::from_str(&svg, &options).unwrap();
        // Image should not be loaded, so pixel stays at default (transparent)
        let mut pixmap = resvg::tiny_skia::Pixmap::new(200, 200).unwrap();
        resvg::render(
            &tree,
            resvg::tiny_skia::Transform::identity(),
            &mut pixmap.as_mut(),
        );
        assert_eq!(
            pixmap.pixel(0, 0).unwrap(),
            resvg::tiny_skia::PremultipliedColorU8::from_rgba(0, 0, 0, 0).unwrap()
        );
    }

    #[test]
    fn file_fetcher() {
        let abs_path = std::path::Path::new("./test_data/gray.png")
            .canonicalize()
            .unwrap();
        let file_url = format!("file://{}", abs_path.display());
        let fetched = FileResolver::new().fetch(&file_url).unwrap();
        assert_eq!(
            fetched.body.as_slice(),
            include_bytes!("../test_data/gray.png").as_slice()
        );
        assert!(FileResolver::new()
            .fetch("https://example.com/a.png")
            .is_none());
        assert!(FileResolver::with_allowed_dirs(vec![PathBuf::from("/tmp")])
            .fetch(&file_url)
            .is_none());
    }

    #[test]
    fn fallback_fetcher() {
        let abs_path = std::path::Path::new("./test_data/gray.png")
            .canonicalize()
            .unwrap();
        let file_url = format!("file://{}", abs_path.display());
        // primary は許可外で失敗、fallback で取得できる
        let fetcher = FileResolver::with_allowed_dirs(vec![PathBuf::from("/tmp")])
            .with_fallback(FileResolver::new());
        assert!(fetcher.fetch(&file_url).is_some());
    }

    #[test]
    fn file_resolver_relative_path_uses_resources_dir() {
        let test_data_dir = std::path::Path::new("./test_data").canonicalize().unwrap();
        let resolver = FileResolver::with_allowed_dirs(vec![test_data_dir.clone()]);
        let options = Options {
            resources_dir: Some(test_data_dir),
            ..Options::default()
        };
        // `gray.png` exists in `resources_dir`, not in the current directory.
        assert!(matches!(
            resolver.get_image_kind("file://gray.png", &options),
            Some(ImageKind::PNG(_))
        ));
    }

    #[test]
    fn file_resolver_relative_path_cannot_escape_allowed_dirs() {
        // A copy of `test_data/gray.png` outside the allowed directory.
        let outside = std::env::temp_dir().join(format!(
            "usvg-remote-resolvers-{}-escape",
            std::process::id()
        ));
        std::fs::create_dir_all(outside.join("test_data")).unwrap();
        std::fs::copy("./test_data/gray.png", outside.join("test_data/gray.png")).unwrap();

        let test_data_dir = std::path::Path::new("./test_data").canonicalize().unwrap();
        let resolver = FileResolver::with_allowed_dirs(vec![test_data_dir]);
        let options = Options {
            resources_dir: Some(outside.clone()),
            ..Options::default()
        };
        // Relative to the current directory this is the allowed `./test_data/gray.png`,
        // but usvg would read `<outside>/test_data/gray.png`.
        let resolved = resolver.get_image_kind("file://test_data/gray.png", &options);
        let resolved_fn = resolver.clone().into_fn()("file://test_data/gray.png", &options);
        std::fs::remove_dir_all(&outside).unwrap();
        assert!(resolved.is_none());
        assert!(resolved_fn.is_none());
    }

    #[test]
    fn file_resolver_without_allowed_dirs_keeps_relative_paths() {
        let options = Options {
            resources_dir: Some(std::path::PathBuf::from("test_data")),
            ..Options::default()
        };
        assert!(matches!(
            FileResolver::new().get_image_kind("file://gray.png", &options),
            Some(ImageKind::PNG(_))
        ));
    }
}
