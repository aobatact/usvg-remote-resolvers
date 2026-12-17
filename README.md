# usvg-remote-resolvers


[![Doc](https://docs.rs/usvg-remote-resolvers/badge.svg)](https://docs.rs/usvg-remote-resolvers) 
[![Crate](https://img.shields.io/crates/v/usvg-remote-resolvers.svg)](https://crates.io/crates/usvg-remote-resolvers)


`usvg-remote-resolvers` is a Rust library that provides remote resource resolvers for the `usvg` library. It allows you to fetch and resolve external resources such as images and fonts referenced in SVG files.

## Features

- Fetch remote images and fonts
- Integrate seamlessly with `usvg`
- Customizable resolvers

## Installation

Add the following to your `Cargo.toml`:

```toml
[dependencies]
usvg-remote-resolvers = "0.3"
```

The default features enable the blocking reqwest resolver with rustls as the TLS
backend. The reqwest-based resolvers need a TLS feature to fetch `https://` URLs:
with `default-features = false`, enable `rustls-tls` or `native-tls` as well.

```toml
[dependencies]
usvg-remote-resolvers = { version = "0.3", default-features = false, features = ["reqwest", "rustls-tls"] }
```

## Usage

```rust
use usvg_remote_resolvers::BlockingReqwestResolver;
let resolver = BlockingReqwestResolver::default();
let mut options = usvg::Options::default();
options.image_href_resolver.resolve_string = resolver.into_fn();

let tree = usvg::Tree::from_str(
    r#"<svg xmlns="http://www.w3.org/2000/svg">
        <image href="https://example.com/sample.png" />
    </svg>"#,
    &options,
)
.unwrap();
```

### WebAssembly (WASIp3)

Enable the `wasip3` feature to fetch images via the host's `wasi:http/client@0.3.0`
interface when building a component for `wasm32-wasip2`.

The resolver blocks while waiting for the HTTP response, and the Component Model
only allows that inside an **async** export. Call it from an async WASIp3 export
such as `wasi:cli/run@0.3.0` (via `wasip3::cli::command::export!` in a `cdylib`)
or a `wasi:http` handler. Calling it from a plain `fn main()` traps with
`cannot block a synchronous task before returning`.

```toml
[lib]
crate-type = ["cdylib"]

[dependencies]
usvg = "0.47"
usvg-remote-resolvers = { version = "0.3", default-features = false, features = ["wasip3"] }
wasip3 = "0.7"
```

```rust
use usvg_remote_resolvers::{HrefStringResolver, wasip3::WasiP3HttpResolver};

struct Cmd;

impl wasip3::exports::cli::run::Guest for Cmd {
    async fn run() -> Result<(), ()> {
        let mut options = usvg::Options::default();
        WasiP3HttpResolver::new().set_into_options(&mut options);
        let svg = r#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10">
            <image href="https://example.com/image.png" width="10" height="10"/>
        </svg>"#;
        let _tree = usvg::Tree::from_str(svg, &options).map_err(|_| ())?;
        Ok(())
    }
}

wasip3::cli::command::export!(Cmd);
```

Build and run with a host that supports the (draft) WASIp3 `wasi:http` interface:

```sh
cargo build --target wasm32-wasip2 --release
wasmtime run -S p3 -S http -W component-model-async target/wasm32-wasip2/release/your_crate.wasm
```

By default, redirects are followed (up to 10, but never from `https` to `http`),
a `User-Agent` of `usvg-remote-resolvers/<version>` is sent, the connect,
first-byte and between-bytes timeouts are 30 seconds, and bodies larger than
64 MiB are rejected. User info in the URL is sent as HTTP Basic authentication.
All of these can be configured. When rendering untrusted SVGs, restrict which
URLs may be fetched (including redirect targets) with a URL filter:

```rust
use std::time::Duration;

let resolver = WasiP3HttpResolver::new()
    .with_user_agent("my-app/1.0")
    .with_max_redirects(5)
    .with_timeout(Duration::from_secs(10))
    .with_max_body_size(8 * 1024 * 1024)
    .with_url_filter(|url| {
        url.scheme() == "https" && url.host_str() == Some("images.example.com")
    });
```

## License

This project is licensed under the MIT License. See the [LICENSE](LICENSE) file for details.

## Contributing

Contributions are welcome! Please open an issue or submit a pull request.

## Contact

For any questions or suggestions, please open an issue on GitHub.
