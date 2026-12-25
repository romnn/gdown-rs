//! Orchestrates single-file downloads and Google Drive confirmation handling.

use std::path::{Path, PathBuf};

use reqwest::header::{CONTENT_RANGE, RANGE};
use reqwest::{Client, Response, StatusCode};
use tokio::io::AsyncWriteExt;
use url::Url;

use crate::client::{
    build_client, content_length, default_file_user_agent, read_response_limited,
    sanitize_filename, stream_response,
};
use crate::error::{Error, Result};
use crate::parse::{
    confirm_token_from_headers, confirm_token_from_html, extract_resource_key,
    filename_from_response, parse_url, title_from_html, url_from_gdrive_confirmation,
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
    /// Converts a recognized Google Drive sharing URL into a direct-download request.
    pub fuzzy: bool,
    /// Overrides the default export format for Google Docs, Sheets, or Slides.
    pub format: Option<String>,
}

/// Downloads one file from Google Drive or another HTTP URL.
///
/// Exactly one of [`DownloadOptions::url`] and [`DownloadOptions::id`] must be present.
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
/// Returns another error when options conflict, the server answers with an error status, HTTP or
/// filesystem operations fail, or Google Drive confirmation data cannot be resolved.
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
        fuzzy = opts.fuzzy,
        resume = opts.options.resume,
    )
)]
pub(crate) async fn download_named(
    opts: &DownloadOptions,
    output_named_by: NamedBy,
) -> Result<Option<String>> {
    let mut url = resolve_url_or_id(&opts.url, &opts.id, |id| {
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

    let url_origin = url.clone();
    let resource_key = extract_resource_key(&url_origin);

    let client = build_client(
        opts.options.proxy.as_deref(),
        opts.options.use_cookies,
        user_agent,
        opts.options.verify,
    )?;

    let parsed = parse_url(&url);
    let gdrive_file_id = parsed.file_id;

    if opts.fuzzy
        && let Some(ref fid) = gdrive_file_id
    {
        url = format!("https://drive.google.com/uc?id={fid}");
        if let Some(ref rk) = resource_key {
            url = format!("{url}&resourcekey={rk}");
        }
    }

    let is_gdrive_download_link = if opts.fuzzy && gdrive_file_id.is_some() {
        true
    } else {
        parsed.is_download_link
    };

    if !is_gdrive_download_link
        && !opts.fuzzy
        && let Some(ref fid) = gdrive_file_id
    {
        tracing::warn!(
            file_id = %fid,
            suggested_url = %format!("https://drive.google.com/uc?id={fid}"),
            "not a direct download link; consider using --fuzzy"
        );
    }

    let (res, current_url) = resolve_gdrive_response(
        &client,
        url,
        &url_origin,
        gdrive_file_id.as_deref(),
        is_gdrive_download_link,
        resource_key.as_deref(),
        opts.format.as_deref(),
    )
    .await?;

    let filename_from_url = if gdrive_file_id.is_some() && is_gdrive_download_link {
        filename_from_response(&res)
    } else {
        None
    }
    .or_else(|| {
        let url_path = Url::parse(&current_url)
            .map(|u| u.path().to_string())
            .unwrap_or_default();
        let basename = Path::new(&url_path).file_name().map_or_else(
            || "download".to_string(),
            |f| f.to_string_lossy().to_string(),
        );
        Some(sanitize_filename(&basename))
    })
    .unwrap_or_else(|| "download".to_string());

    let (output, named_by) = match opts.options.output.as_deref() {
        Some("-") => return download_to_stdout(res, opts, &url_origin, &current_url).await,
        Some(path) if output_named_by == NamedBy::Server || !is_directory(path) => {
            (PathBuf::from(path), output_named_by)
        }
        directory => {
            let directory = Path::new(directory.unwrap_or_default());
            tokio::fs::create_dir_all(directory).await?;
            (directory.join(&filename_from_url), NamedBy::Server)
        }
    };
    let output = output.to_string_lossy();

    download_to_file(
        &client,
        res,
        &current_url,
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

async fn resolve_gdrive_response(
    client: &Client,
    initial_url: String,
    url_origin: &str,
    gdrive_file_id: Option<&str>,
    is_gdrive_download_link: bool,
    resource_key: Option<&str>,
    format: Option<&str>,
) -> Result<(Response, String)> {
    let url_after_fuzzy = initial_url.clone();
    let mut current_url = initial_url;
    let mut res;

    loop {
        res = client.get(&current_url).send().await?;

        if !(gdrive_file_id.is_some() && is_gdrive_download_link) {
            break;
        }

        if current_url == url_after_fuzzy
            && res.status().as_u16() == 500
            && let Some(fid) = gdrive_file_id
        {
            current_url = format!("https://drive.google.com/open?id={fid}");
            if let Some(rk) = resource_key {
                current_url = format!("{current_url}&resourcekey={rk}");
            }
            continue;
        }

        let content_type = res
            .headers()
            .get("Content-Type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string();

        if content_type.starts_with("text/html") {
            let headers = res.headers().clone();
            let text = read_response_limited(res).await?;

            if let Some(title) = title_from_html(&text)
                && let Some(fid) = gdrive_file_id
            {
                let redirect = if title.ends_with(" - Google Docs") {
                    let fmt = format.unwrap_or("docx");
                    Some(format!(
                        "https://docs.google.com/document/d/{fid}/export?format={fmt}"
                    ))
                } else if title.ends_with(" - Google Sheets") {
                    let fmt = format.unwrap_or("xlsx");
                    Some(format!(
                        "https://docs.google.com/spreadsheets/d/{fid}/export?format={fmt}"
                    ))
                } else if title.ends_with(" - Google Slides") {
                    let fmt = format.unwrap_or("pptx");
                    Some(format!(
                        "https://docs.google.com/presentation/d/{fid}/export?format={fmt}"
                    ))
                } else {
                    None
                };
                if let Some(new_url) = redirect {
                    current_url = new_url;
                    continue;
                }
            }

            match url_from_gdrive_confirmation(&text) {
                Ok(new_url) => {
                    current_url = append_resource_key(new_url, resource_key);
                    continue;
                }
                Err(e) => {
                    if let Some(fid) = gdrive_file_id {
                        let token = confirm_token_from_headers(&headers)
                            .or_else(|| confirm_token_from_html(&text));
                        if let Some(token) = token {
                            let new_url = format!(
                                "https://drive.google.com/uc?export=download&id={fid}&confirm={token}"
                            );
                            current_url = append_resource_key(new_url, resource_key);
                            continue;
                        }
                    }
                    return Err(Error::FileUrlRetrieval(format!(
                        "Failed to retrieve file url:\n\n\t{e}\n\n\
                         You may still be able to access the file from the browser:\
                         \n\n\t{url_origin}\n"
                    )));
                }
            }
        }

        if let Some(cd) = res.headers().get("Content-Disposition")
            && let Ok(cd_str) = cd.to_str()
            && cd_str.ends_with("pptx")
            && let Some(fmt) = format
            && fmt != "pptx"
            && let Some(fid) = gdrive_file_id
        {
            current_url =
                format!("https://docs.google.com/presentation/d/{fid}/export?format={fmt}");
            continue;
        }

        break;
    }

    Ok((res.error_for_status()?, current_url))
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
            res = client
                .get(current_url)
                .header(RANGE, format!("bytes={offset}-"))
                .send()
                .await?
                .error_for_status()?;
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

fn append_resource_key(mut url: String, resource_key: Option<&str>) -> String {
    if let Some(rk) = resource_key
        && !url.contains("resourcekey=")
    {
        if url.contains('?') {
            url = format!("{url}&resourcekey={rk}");
        } else {
            url = format!("{url}?resourcekey={rk}");
        }
    }
    url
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
