//! Orchestrates single-file downloads and Google Drive confirmation handling.

use std::path::{Path, PathBuf};

use reqwest::header::{CONTENT_DISPOSITION, CONTENT_RANGE, CONTENT_TYPE, RANGE};
use reqwest::{Client, Response, StatusCode};
use tokio::io::AsyncWriteExt;
use url::Url;

use crate::client::{
    build_client, content_length, default_file_user_agent, read_response_limited,
    sanitize_filename, stream_response,
};
use crate::error::{Error, Result};
use crate::parse::{
    Document, DriveLink, append_resource_key, filename_from_response, is_google_drive_url,
    parse_url, url_from_gdrive_confirmation,
};
use crate::types::{Options, resolve_url_or_id};

/// Configures a single-file download.
#[derive(Debug, Clone, Default)]
pub struct DownloadOptions {
    /// Supplies the source URL when `id` is [`None`].
    pub url: Option<String>,
    /// Supplies a Google Drive file ID when `url` is [`None`].
    pub id: Option<String>,
    /// Controls output, transport, resumption, and progress reporting.
    pub options: Options,
    /// Overrides the default export format for Google Docs, Sheets, or Slides.
    pub format: Option<String>,
}

/// Downloads one file from Google Drive or another HTTP URL.
///
/// Exactly one of [`DownloadOptions::url`] and [`DownloadOptions::id`] must be present.
/// Every link that [`parse_url`] recognizes as a file downloads that file.
/// A successful filesystem download returns its output path, while standard-output transfers
/// return [`None`].
/// Filesystem transfers write to the output path with `.gdown.part` appended, and rename that file
/// only after the response is written successfully.
/// Resuming continues the same partial file, which stays as it is when the server refuses.
/// An existing file is replaced only when [`Options::output`] names it.
///
/// # Errors
///
/// Returns [`Error::AlreadyExists`] when the name taken from the response or URL is in use, except
/// for a file that is skipped because the download resumes.
/// Returns [`Error::FileUrlRetrieval`] when Google Drive answers with a web page instead of a file.
/// Returns another error when options conflict, the link names a folder, the server answers with an
/// error status, or HTTP or filesystem operations fail.
pub async fn download(opts: &DownloadOptions) -> Result<Option<String>> {
    download_named(opts, NamedBy::Caller).await
}

/// Who picked the name of a downloaded file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NamedBy {
    /// The caller, who may name an existing file to replace it.
    Caller,
    /// The remote side, whose names must not replace anything.
    Server,
}

/// Downloads one file to an output path that `output_named_by` picked.
#[tracing::instrument(
    name = "download",
    level = "info",
    skip(opts, output_named_by),
    fields(
        url = ?opts.url,
        id = ?opts.id,
        output = ?opts.options.output,
        resume = opts.options.resume,
    )
)]
pub(crate) async fn download_named(
    opts: &DownloadOptions,
    output_named_by: NamedBy,
) -> Result<Option<String>> {
    let url_origin = resolve_url_or_id(&opts.url, &opts.id, |id| {
        format!("https://drive.google.com/uc?id={id}")
    })?;

    // A path that is known before the response saves the request.
    if let Some(output) = opts.options.output.as_deref()
        && is_already_downloaded(Path::new(output), opts)
    {
        return Ok(Some(output.to_string()));
    }

    let user_agent = opts
        .options
        .user_agent
        .as_deref()
        .unwrap_or(default_file_user_agent());

    let client = build_client(
        opts.options.proxy.as_deref(),
        opts.options.use_cookies,
        user_agent,
        opts.options.verify,
    )?;

    let RemoteFile { url, response } = match parse_url(&url_origin) {
        Some(link) if link.is_folder => {
            return Err(Error::InvalidInput(format!(
                "{url_origin} is a folder, not a file"
            )));
        }
        Some(link) => open_drive_file(&client, &link, opts.format.as_deref()).await?,
        None => RemoteFile {
            response: request_file(&client, &url_origin, 0).await?,
            url: url_origin.clone(),
        },
    };

    let remote_name = if is_google_drive_url(&url_origin) {
        filename_from_response(&response)
    } else {
        None
    }
    .unwrap_or_else(|| filename_from_url(&url));

    let (output, named_by) = match opts.options.output.as_deref() {
        Some("-") => return download_to_stdout(response, opts, &url_origin, &url).await,
        Some(path) if output_named_by == NamedBy::Server || !is_directory(path) => {
            (PathBuf::from(path), output_named_by)
        }
        directory => {
            let directory = Path::new(directory.unwrap_or_default());
            tokio::fs::create_dir_all(directory).await?;
            (directory.join(&remote_name), NamedBy::Server)
        }
    };
    let output = output.to_string_lossy();

    download_to_file(
        &client,
        response,
        &url,
        &url_origin,
        &output,
        named_by,
        opts,
    )
    .await
}

/// Returns whether resuming finds a finished file.
fn is_already_downloaded(output: &Path, opts: &DownloadOptions) -> bool {
    let is_finished = opts.options.resume && output.is_file();
    if is_finished {
        tracing::debug!(output = %output.display(), "skipping already downloaded file");
    }
    is_finished
}

/// Returns whether an output path from the caller stands for a directory to put the file into.
fn is_directory(output: &str) -> bool {
    output.ends_with(std::path::is_separator) || Path::new(output).is_dir()
}

/// Returns the last component of a URL's path as a file name.
fn filename_from_url(url: &str) -> String {
    let path = Url::parse(url)
        .map(|url| url.path().to_string())
        .unwrap_or_default();
    Path::new(&path).file_name().map_or_else(
        || "download".to_string(),
        |name| sanitize_filename(&name.to_string_lossy()),
    )
}

/// A file that a server has started to send.
struct RemoteFile {
    /// Address that serves the file, and can serve the rest of it later.
    url: String,
    response: Response,
}

/// Requests the bytes of a file from `offset` on.
///
/// A web page about the file is an error, so it never ends up on disk in its place.
async fn request_file(client: &Client, url: &str, offset: u64) -> Result<Response> {
    let mut request = client.get(url);
    if offset > 0 {
        request = request.header(RANGE, format!("bytes={offset}-"));
    }
    let response = request.send().await?;

    if is_google_drive_url(url) && is_web_page(&response) {
        let status = response.status();
        let page = read_response_limited(response).await?;
        return Err(page_error(status, &page, url));
    }
    Ok(response.error_for_status()?)
}

/// Requests a file on Google Drive, going through the page that may stand in front of it.
async fn open_drive_file(
    client: &Client,
    link: &DriveLink,
    format: Option<&str>,
) -> Result<RemoteFile> {
    let url = link.url("uc");
    let response = client.get(&url).send().await?;

    let url = if !response.status().is_success() || is_web_page(&response) {
        url_behind_page(client, link, format, response).await?
    } else if format.is_some_and(|format| format != "pptx")
        && filename_from_response(&response).is_some_and(|name| {
            Path::new(&name)
                .extension()
                .is_some_and(|extension| extension == "pptx")
        })
    {
        // Google exports a presentation right away, but only in this format.
        Document::Presentation.export_url(&link.id, format)
    } else {
        return Ok(RemoteFile { url, response });
    };

    Ok(RemoteFile {
        response: request_file(client, &url, 0).await?,
        url,
    })
}

/// Finds the address that serves the file behind a page.
///
/// The page is either that of a document, which has to be exported, or a question whether to
/// download a file that Google did not scan for viruses.
async fn url_behind_page(
    client: &Client,
    link: &DriveLink,
    format: Option<&str>,
    response: Response,
) -> Result<String> {
    let status = response.status();
    let mut page_url = response.url().clone();
    let mut page = read_response_limited(response).await?;

    // Google refuses to serve a document as a file, and only the document's own page tells its kind.
    if !status.is_success() && !page.contains("uc-error-subcaption") {
        let response = client.get(link.url("open")).send().await?;
        page_url = response.url().clone();
        page = read_response_limited(response).await?;
    }

    if let Some(document) = Document::from_url(&page_url) {
        return Ok(document.export_url(&link.id, format));
    }
    match url_from_gdrive_confirmation(&page) {
        Ok(url) => Ok(append_resource_key(url, link.resource_key.as_deref())),
        Err(_) => Err(page_error(status, &page, &link.url("uc"))),
    }
}

/// Returns whether a response is a web page to look at.
///
/// An HTML file that is downloaded comes with a `Content-Disposition` header.
fn is_web_page(response: &Response) -> bool {
    let headers = response.headers();
    !headers.contains_key(CONTENT_DISPOSITION)
        && headers
            .get(CONTENT_TYPE)
            .and_then(|content_type| content_type.to_str().ok())
            .is_some_and(|content_type| content_type.starts_with("text/html"))
}

/// Explains a page that Google Drive sent instead of a file.
fn page_error(status: StatusCode, page: &str, url: &str) -> Error {
    let reason = match url_from_gdrive_confirmation(page) {
        Ok(_) => "It asks for another confirmation.".to_string(),
        Err(err) => err.to_string(),
    };
    Error::FileUrlRetrieval(format!(
        "Google Drive answered with a web page (HTTP {status}) instead of the file. {reason} \
         You may still be able to access the file from the browser: {url}"
    ))
}

async fn download_to_file(
    client: &Client,
    mut res: Response,
    current_url: &str,
    url_origin: &str,
    output: &str,
    named_by: NamedBy,
    opts: &DownloadOptions,
) -> Result<Option<String>> {
    let output_path = Path::new(output);
    if is_already_downloaded(output_path, opts) {
        return Ok(Some(output.to_string()));
    }
    // A broken link has the name too, although it does not exist as a file.
    if named_by == NamedBy::Server && output_path.symlink_metadata().is_ok() {
        return Err(Error::AlreadyExists {
            path: output_path.to_path_buf(),
        });
    }

    // Other programs name their partial files `.part`, so this has to be more specific.
    let part_file = PathBuf::from(format!("{output}.gdown.part"));
    let mut offset = if opts.options.resume {
        tokio::fs::metadata(&part_file)
            .await
            .map_or(0, |part_file| part_file.len())
    } else {
        0
    };

    // A partial file with every byte only needs its final name.
    // Servers refuse a range that starts after the last byte.
    if offset == 0 || content_length(&res) != Some(offset) {
        if offset > 0 {
            res = request_file(client, current_url, offset).await?;
            match res.status() {
                // The server ignored the range and sends the whole file.
                StatusCode::OK => offset = 0,
                StatusCode::PARTIAL_CONTENT if is_rest_from(&res, offset) => {}
                status => {
                    return Err(Error::Parse(format!(
                        "the server did not send the rest of the file from byte {offset} on \
                         (HTTP {status})"
                    )));
                }
            }
        }

        if !opts.options.quiet {
            log_download_info(url_origin, current_url, output, offset > 0, &part_file);
        }

        let mut file = if offset > 0 {
            tokio::fs::OpenOptions::new()
                .append(true)
                .open(&part_file)
                .await?
        } else {
            tokio::fs::File::create(&part_file).await?
        };
        let total = content_length(&res).map(|remaining| offset + remaining);
        stream_response(
            &mut res,
            &mut file,
            opts.options.progress.as_deref(),
            total,
            opts.options.speed,
            offset,
        )
        .await?;
        // The file closes here, before the rename moves it into place.
    }

    move_into_place(&part_file, output_path, named_by).await?;

    Ok(Some(output.to_string()))
}

/// Gives a finished download its final name.
async fn move_into_place(part_file: &Path, output: &Path, named_by: NamedBy) -> Result<()> {
    if named_by == NamedBy::Caller {
        return Ok(tokio::fs::rename(part_file, output).await?);
    }

    // Creating a file fails when anything took the name during the transfer, while a rename would
    // replace it.
    // The rename then replaces only this new file.
    tokio::fs::File::create_new(output)
        .await
        .map_err(|err| match err.kind() {
            std::io::ErrorKind::AlreadyExists => Error::AlreadyExists {
                path: output.to_path_buf(),
            },
            _ => err.into(),
        })?;
    if let Err(err) = tokio::fs::rename(part_file, output).await {
        // The empty file would pass for a finished download when resuming.
        tokio::fs::remove_file(output).await?;
        return Err(err.into());
    }
    Ok(())
}

/// Returns whether a partial response holds every byte from `offset` to the end of the file.
///
/// A server may also answer with less than it was asked for.
fn is_rest_from(res: &Response, offset: u64) -> bool {
    res.headers()
        .get(CONTENT_RANGE)
        .and_then(|range| range.to_str().ok())
        .and_then(|range| {
            let (last, total) = range
                .strip_prefix(&format!("bytes {offset}-"))?
                .split_once('/')?;
            let end = last.parse::<u64>().ok()?.checked_add(1)?;
            Some(end == total.parse::<u64>().ok()?)
        })
        .unwrap_or(false)
}

async fn download_to_stdout(
    mut res: Response,
    opts: &DownloadOptions,
    url_origin: &str,
    current_url: &str,
) -> Result<Option<String>> {
    if opts.options.resume {
        return Err(Error::InvalidInput(
            "cannot use --continue when output is stdout".to_string(),
        ));
    }

    if !opts.options.quiet {
        tracing::info!("downloading to stdout");
        if url_origin == current_url {
            tracing::info!(from = %current_url, "source");
        } else {
            tracing::info!(from_original = %url_origin, from_redirected = %current_url, "source");
        }
    }

    let total = content_length(&res);
    let progress = opts.options.progress.as_deref();
    let mut out = tokio::io::stdout();

    stream_response(&mut res, &mut out, progress, total, opts.options.speed, 0).await?;

    out.flush().await?;
    Ok(None)
}

fn log_download_info(
    url_origin: &str,
    current_url: &str,
    output: &str,
    resume: bool,
    part_file: &Path,
) {
    tracing::info!("downloading");
    if resume {
        tracing::info!(part_file = %part_file.display(), "resuming");
    }
    if url_origin == current_url {
        tracing::info!(from = %current_url, "source");
    } else {
        tracing::info!(from_original = %url_origin, from_redirected = %current_url, "source");
    }
    let abs_output = std::fs::canonicalize(output).unwrap_or_else(|_| PathBuf::from(output));
    tracing::info!(to = %abs_output.display(), "destination");
}
