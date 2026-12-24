# gdown (Rust)

<p align="center">
  <a href="https://github.com/romnn/gdown-rs/actions/workflows/build.yaml"
    ><img
      alt="build status"
      src="https://img.shields.io/github/actions/workflow/status/romnn/gdown-rs/build.yaml?branch=main&label=build"
  /></a>
  <a href="https://github.com/romnn/gdown-rs/actions/workflows/test.yaml"
    ><img
      alt="test status"
      src="https://img.shields.io/github/actions/workflow/status/romnn/gdown-rs/test.yaml?branch=main&label=test"
  /></a>
  <a href="https://deps.rs/repo/github/romnn/gdown-rs"
    ><img alt="dependency status" src="https://deps.rs/repo/github/romnn/gdown-rs/status.svg"
  /></a>
</p>

This repository is a Rust port of the upstream Python project:

- https://github.com/wkentaro/gdown

It provides:

- A `gdown` **CLI** that mirrors the upstream CLI surface as closely as practical.
- A `gdown` **library crate** for embedding in other Rust projects.

The main goal is the same as upstream: download files (and folders) from Google Drive links that are shared as **"Anyone with the link"**.

## What it does

- **Google Drive files**
  - Accepts file IDs (e.g. `1abc...`) and a variety of Google Drive URL shapes.
  - Handles Google Drive confirmation pages (virus-scan / quota / large file warnings).
  - Supports Google Docs/Sheets/Slides export via `--format`.

- **Google Drive folders**
  - Accepts folder IDs and folder URLs.
  - Recursively downloads the folder tree, with any number of files.
  - Exports Google Docs/Sheets/Slides under a name with the extension of their format.
  - Goes on after a file that cannot be downloaded, and names it at the end.

- **Streaming by default**
  - File bodies are streamed to disk (or stdout) using a fixed-size buffer.
  - Confirmation HTML pages are read with a hard limit (`512KiB`) to avoid accidental RAM blowups.

## Installation

### CLI

Pick one:

```bash
# With Homebrew
brew install --cask romnn/tap/gdown

# From source, which compiles it and takes a few minutes
cargo install --locked --git https://github.com/romnn/gdown-rs gdown-cli
```

## CLI usage

### Download a file

```bash
gdown FILE_ID
gdown "https://drive.google.com/uc?id=FILE_ID"
gdown "https://drive.google.com/file/d/FILE_ID/view?usp=sharing"
```

### Choose output path

```bash
gdown FILE_ID -O output.bin
gdown FILE_ID -O ./downloads/
```

A file is replaced only when `-O` names it. If the name comes from Google Drive and is already taken,
gdown stops with an error.

### Stream to stdout

```bash
gdown FILE_ID -O - > output.bin
```

### Resume

```bash
gdown FILE_ID -O output.bin --continue
```

### Download a folder

```bash
gdown FOLDER_ID --folder -O ./out/
gdown "https://drive.google.com/drive/folders/FOLDER_ID?usp=sharing" -O ./out/
```

The link of a folder tells that it is one. A bare ID and an `open?id=` link do not, so they need
`--folder`. Entries of a folder that have the same name go into directories that are named after
their Google Drive ID.

### Export Google Docs/Sheets/Slides

```bash
gdown DOC_ID --format pdf
gdown SHEET_ID --format xlsx
gdown SLIDES_ID --format pdf
gdown FOLDER_ID --folder --format pdf
```

### Proxy / TLS / speed limiting

```bash
gdown FILE_ID --proxy http://proxy:8080
gdown FILE_ID --no-check-certificate
gdown FILE_ID --speed 10MB
```

## Library usage

Add to `Cargo.toml`, with Tokio to run the async calls:

```toml
[dependencies]
gdown = { git = "https://github.com/romnn/gdown-rs" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

Rustls is the default TLS backend. To use the platform-native TLS backend instead:

```toml
[dependencies]
gdown = { git = "https://github.com/romnn/gdown-rs", default-features = false, features = ["native-tls"] }
```

On Linux, `native-tls` uses OpenSSL. The `native-tls-vendored` feature builds a vendored copy of
OpenSSL. The `default-tls`, `native-tls-no-alpn`, `native-tls-vendored-no-alpn`, `rustls`, and
`rustls-no-provider` features also forward directly to Reqwest. Applications using
`rustls-no-provider` must install a process-wide Rustls crypto provider before constructing a
client.

### Download a file

```rust
use gdown::{download, DownloadOptions, Options};

#[tokio::main]
async fn main() -> Result<(), gdown::Error> {
    let opts = DownloadOptions {
        url: Some("https://drive.google.com/uc?id=FILE_ID".to_string()),
        options: Options {
            output: Some("output.bin".to_string()),
            quiet: true,
            ..Options::default()
        },
        ..DownloadOptions::default()
    };

    let _path = download(&opts).await?;
    Ok(())
}
```

### Download a folder

```rust
use gdown::{download_folder, DownloadFolderOptions, Options};

#[tokio::main]
async fn main() -> Result<(), gdown::Error> {
    let opts = DownloadFolderOptions {
        url: Some("https://drive.google.com/drive/folders/FOLDER_ID".to_string()),
        options: Options {
            output: Some("./out/".to_string()),
            ..Options::default()
        },
        ..DownloadFolderOptions::default()
    };

    let _files = download_folder(&opts).await?;
    Ok(())
}
```

## Tests

```bash
mise install
task test
task lint:fc
```

## Notes / differences from upstream

- This port aims to match upstream behavior closely, but it is not a byte-for-byte reimplementation.

## License

MIT
