//! Lists, resolves, and downloads shared Google Drive folders.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::client::{build_client, default_folder_user_agent, sanitize_filename};
use crate::download::{DownloadOptions, NamedBy, download_named};
use crate::error::{Error, FailedDownload, Result};
use crate::parse::{DirEntry, DriveLink, parse_folder_page, parse_url};
use crate::types::{Options, resolve_url_or_id};

/// A flat entry with full relative path, for recursive listings.
#[derive(Debug, Clone)]
pub struct FlatEntry {
    /// Google Drive identifier used for downloads or child listings.
    pub id: String,
    /// Slash-separated path relative to the opened folder.
    pub path: String,
    /// Indicates whether the entry is a folder rather than a downloadable file.
    pub is_folder: bool,
}

/// A listed entry and the path that it is downloaded to.
struct LocalEntry {
    entry: DirEntry,
    path: PathBuf,
}

/// Lazily lists and downloads content from a shared Google Drive folder.
///
/// [`DriveFolder::open`] creates the handle without making an HTTP request.
/// Directory listings are fetched one level at a time and cached by folder ID for reuse.
pub struct DriveFolder {
    root: DriveLink,
    client: reqwest::Client,
    cache: tokio::sync::Mutex<HashMap<String, Vec<DirEntry>>>,
    /// Options applied to every file downloaded through this handle.
    options: Options,
}

impl DriveFolder {
    /// Opens a Google Drive folder URL with the default folder HTTP client.
    ///
    /// A link that does not tell files from folders, such as `open?id=ID`, counts as a folder here.
    /// No HTTP requests are made until a listing or download method is called.
    ///
    /// # Errors
    ///
    /// Returns an error if the URL is not a Google Drive link.
    pub fn open(url: &str) -> Result<Self> {
        let client = build_client(None, true, default_folder_user_agent(), true)?;
        Self::open_with_client(url, client)
    }

    /// Opens a Google Drive folder URL with a caller-provided HTTP client.
    ///
    /// The client is retained for all uncached listing requests.
    /// No HTTP requests are made by this constructor.
    ///
    /// # Errors
    ///
    /// Returns an error if the URL is not a Google Drive link.
    pub fn open_with_client(url: &str, client: reqwest::Client) -> Result<Self> {
        let root = parse_url(url).ok_or_else(|| {
            Error::InvalidInput(format!("{url} is not a link to a Google Drive folder"))
        })?;

        Ok(Self {
            root,
            client,
            cache: tokio::sync::Mutex::new(HashMap::new()),
            options: Options::default(),
        })
    }

    /// Replaces the options applied to subsequent file downloads.
    #[must_use]
    pub fn with_options(mut self, options: Options) -> Self {
        self.options = options;
        self
    }

    /// Lists the direct children of a folder.
    ///
    /// Successful results are cached and later calls return a cloned snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP request fails or Google Drive does not answer with a listing.
    pub async fn list(&self, folder: &DriveLink) -> Result<Vec<DirEntry>> {
        {
            let cache = self.cache.lock().await;
            if let Some(entries) = cache.get(&folder.id) {
                return Ok(entries.clone());
            }
        }

        let entries = self.fetch_children(folder).await?;
        self.cache
            .lock()
            .await
            .insert(folder.id.clone(), entries.clone());
        Ok(entries)
    }

    /// Lists the direct children of the opened root folder.
    ///
    /// # Errors
    ///
    /// Returns an error if the HTTP request fails or the response cannot be parsed.
    pub async fn list_root(&self) -> Result<Vec<DirEntry>> {
        self.list(&self.root).await
    }

    /// Resolves a `/`-separated path relative to the opened root.
    ///
    /// Empty path segments are ignored and names are matched exactly.
    ///
    /// # Errors
    ///
    /// Returns an error if any path component is not found or is not a folder.
    pub async fn resolve(&self, path: &str) -> Result<DirEntry> {
        let components: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
        if components.is_empty() {
            return Err(Error::InvalidInput("empty path".to_string()));
        }

        let mut current_folder = self.root.clone();

        for (i, component) in components.iter().enumerate() {
            let children = self.list(&current_folder).await?;
            let child = children
                .iter()
                .find(|c| c.name == *component)
                .ok_or_else(|| {
                    Error::Parse(format!(
                        "not found in Google Drive folder: {component} (in path {path})"
                    ))
                })?
                .clone();

            let is_last = i == components.len().saturating_sub(1);
            if is_last {
                return Ok(child);
            }

            if !child.link.is_folder {
                return Err(Error::Parse(format!(
                    "{component} is not a folder (in path {path})"
                )));
            }
            current_folder = child.link;
        }

        Err(Error::Parse(format!("unexpected end of path: {path}")))
    }

    /// Recursively lists every file and folder below the opened root.
    ///
    /// The root itself is omitted, each path is relative to it, and traversal order is
    /// unspecified.
    ///
    /// # Errors
    ///
    /// Returns an error if any folder page cannot be fetched or parsed.
    pub async fn list_recursive(&self) -> Result<Vec<FlatEntry>> {
        let mut result = Vec::new();
        let mut stack = vec![(self.root.clone(), String::new())];

        while let Some((folder, prefix)) = stack.pop() {
            let children = self.list(&folder).await?;
            for child in children {
                let path = if prefix.is_empty() {
                    child.name.clone()
                } else {
                    format!("{prefix}/{}", child.name)
                };

                result.push(FlatEntry {
                    id: child.link.id.clone(),
                    path: path.clone(),
                    is_folder: child.link.is_folder,
                });

                if child.link.is_folder {
                    stack.push((child.link, path));
                }
            }
        }

        Ok(result)
    }

    /// Resolves a remote file path and downloads it to `output`.
    ///
    /// # Errors
    ///
    /// Returns an error if the path cannot be resolved or the download fails.
    pub async fn download(&self, remote_path: &str, output: &Path) -> Result<()> {
        let entry = self.resolve(remote_path).await?;
        // Only documents have a format to choose, and other files keep theirs.
        let format = entry.document.and(self.options.format.clone());
        self.download_url(entry.link.url("uc"), format, output, NamedBy::Caller)
            .await?;
        Ok(())
    }

    /// Downloads a file by its Google Drive file ID.
    ///
    /// Missing parent directories for `output` are created before the request starts.
    ///
    /// # Errors
    ///
    /// Returns an error if the download fails.
    pub async fn download_by_id(&self, id: &str, output: &Path) -> Result<()> {
        let url = format!("https://drive.google.com/uc?id={id}");
        self.download_url(url, self.options.format.clone(), output, NamedBy::Caller)
            .await?;
        Ok(())
    }

    /// Downloads a listed file next to its siblings and returns its local path.
    async fn download_listed(&self, entry: &DirEntry, path: &Path) -> Result<PathBuf> {
        let url = entry.link.url("uc");
        if entry.document.is_none() {
            return self.download_url(url, None, path, NamedBy::Server).await;
        }

        // The listing shows a document without the extension that its export has, and does not tell
        // it from a stored Office file, so the file goes into the directory under its own name.
        let directory = path.with_file_name("");
        let format = self.options.format.clone();
        self.download_url(url, format, &directory, NamedBy::Caller)
            .await
    }

    async fn download_url(
        &self,
        url: String,
        format: Option<String>,
        output: &Path,
        named_by: NamedBy,
    ) -> Result<PathBuf> {
        if let Some(parent) = output.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }

        let opts = DownloadOptions {
            url: Some(url),
            id: None,
            options: Options {
                output: Some(output.to_string_lossy().to_string()),
                format,
                ..self.options.clone()
            },
        };
        let path = download_named(&opts, named_by).await?;
        Ok(path.map_or_else(|| output.to_path_buf(), PathBuf::from))
    }

    /// Downloads a remote directory tree into `dest_dir`, mirroring its contents.
    ///
    /// Subfolders are descended into so the destination has the same structure as Google Drive.
    /// This preserves directory-backed formats such as Apple `.mlpackage` bundles, whose
    /// useful files may be several levels below the selected prefix.
    ///
    /// The returned paths contain downloaded files but not directories.
    /// Empty remote folders are still created locally.
    /// Existing files are skipped when resuming and are never replaced.
    /// Google Docs, Sheets and Slides get the extension of the format they are exported in.
    /// Entries of a folder that share a name go into directories named after their Google Drive ID.
    ///
    /// # Errors
    ///
    /// Returns [`Error::Incomplete`] if some entries could not be downloaded.
    /// Returns another error if the prefix is not a folder that can be listed, or if `dest_dir`
    /// cannot be created.
    pub async fn download_prefix(&self, prefix: &str, dest_dir: &Path) -> Result<Vec<PathBuf>> {
        let dir_entry = self.resolve(prefix).await?;
        if !dir_entry.link.is_folder {
            return Err(Error::InvalidInput(format!("{prefix} is not a directory")));
        }
        self.download_tree(&dir_entry.link, dest_dir).await
    }

    async fn download_tree(&self, folder: &DriveLink, dest_dir: &Path) -> Result<Vec<PathBuf>> {
        let mut files = Vec::new();
        let mut failed = Vec::new();

        let mut pending = VecDeque::from(self.enter(folder, dest_dir).await?);
        while let Some(LocalEntry { entry, path }) = pending.pop_front() {
            let result = if entry.link.is_folder {
                self.enter(&entry.link, &path)
                    .await
                    .map(|entries| pending.extend(entries))
            } else {
                self.download_listed(&entry, &path)
                    .await
                    .map(|file| files.push(file))
            };

            // An entry without a download does not keep the others from being downloaded.
            if let Err(error) = result {
                tracing::error!(
                    path = %path.display(),
                    error = &error as &(dyn std::error::Error + 'static),
                    "skipping an entry that could not be downloaded"
                );
                failed.push(FailedDownload { path, error });
            }
        }

        if failed.is_empty() {
            Ok(files)
        } else {
            Err(Error::Incomplete { failed })
        }
    }

    /// Lists a remote folder, creates its local counterpart, and gives every entry a path in it.
    ///
    /// Google Drive allows entries with equal names, and names that a local file system does not
    /// tell apart, such as those that differ only in case.
    /// Each of these goes into a directory that is named after its ID.
    /// That holds for all of them, not all but one, because the order of a listing can change and a
    /// resumed download has to find the same paths.
    async fn enter(&self, folder: &DriveLink, local_dir: &Path) -> Result<Vec<LocalEntry>> {
        let entries = self.list(folder).await?;
        tokio::fs::create_dir_all(local_dir).await?;

        let format = self.options.format.as_deref();
        let mut uses: HashMap<String, usize> = HashMap::new();
        for entry in &entries {
            *uses.entry(entry.expected_name(format)).or_default() += 1;
        }

        let entries = entries.into_iter().map(|entry| {
            // The ID and the name come from the remote side and must not lead out of the directory.
            let mut directory = local_dir.to_path_buf();
            if uses.get(&entry.expected_name(format)) > Some(&1) {
                directory.push(sanitize_filename(&entry.link.id));
            }
            let path = directory.join(sanitize_filename(&entry.name));
            LocalEntry { entry, path }
        });
        Ok(entries.collect())
    }

    /// Returns the Google Drive identifier of the opened root folder.
    #[must_use]
    pub fn root_id(&self) -> &str {
        &self.root.id
    }

    async fn fetch_children(&self, folder: &DriveLink) -> Result<Vec<DirEntry>> {
        // Unlike the page that a browser shows, this one lists every entry of a large folder.
        let url = folder.url("embeddedfolderview");
        let response = self.client.get(&url).send().await?;
        let status = response.status();
        parse_folder_page(&response.text().await?).ok_or_else(|| {
            Error::Parse(format!(
                "Google Drive did not list the folder {url} (HTTP {status}); \
                 it has to be shared with 'Anyone with the link'"
            ))
        })
    }
}

impl DirEntry {
    /// Returns the local name that the entry would get, in lower case, to compare it with others.
    fn expected_name(&self, format: Option<&str>) -> String {
        let name = sanitize_filename(&self.name).to_lowercase();
        let Some(document) = self.document else {
            return name;
        };
        let extension = format.unwrap_or(document.office_format());
        if Path::new(&name).extension() == Some(OsStr::new(extension)) {
            name
        } else {
            format!("{name}.{extension}")
        }
    }
}

/// Configures a recursive folder download.
#[derive(Debug, Clone, Default)]
pub struct DownloadFolderOptions {
    /// Supplies the folder URL when `id` is [`None`].
    pub url: Option<String>,
    /// Supplies a Google Drive folder ID when `url` is [`None`].
    pub id: Option<String>,
    /// Controls output, transport, resumption, and progress reporting.
    pub options: Options,
}

/// Downloads an entire Google Drive folder tree.
///
/// Exactly one of [`DownloadFolderOptions::url`] and [`DownloadFolderOptions::id`] must
/// be present.
/// The returned strings are local file paths that were downloaded or skipped as already complete.
/// When the configured output ends with a path separator, the folder ID is appended as the local
/// root directory name.
/// Files are named and kept as [`DriveFolder::download_prefix`] describes.
///
/// # Errors
///
/// Returns [`Error::Incomplete`] if some entries could not be downloaded.
/// Returns another error if the input is invalid, the folder cannot be listed, or the output
/// directory cannot be created.
#[tracing::instrument(
    name = "download_folder",
    level = "info",
    skip(opts),
    fields(
        url = ?opts.url,
        id = ?opts.id,
        output = ?opts.options.output,
        quiet = opts.options.quiet,
        resume = opts.options.resume
    )
)]
pub async fn download_folder(opts: &DownloadFolderOptions) -> Result<Vec<String>> {
    let url = resolve_url_or_id(&opts.url, &opts.id, |id| {
        format!("https://drive.google.com/drive/folders/{id}")
    })?;

    let user_agent = opts
        .options
        .user_agent
        .as_deref()
        .unwrap_or(default_folder_user_agent());

    let client = build_client(
        opts.options.proxy.as_deref(),
        opts.options.use_cookies,
        user_agent,
        opts.options.verify,
    )?;

    let folder = DriveFolder::open_with_client(&url, client)?.with_options(opts.options.clone());

    let output = opts.options.output.as_deref().unwrap_or("./");
    let root_dir = if output.ends_with(std::path::is_separator) {
        Path::new(output).join(sanitize_filename(folder.root_id()))
    } else {
        PathBuf::from(output)
    };

    let files = folder.download_tree(&folder.root, &root_dir).await?;

    if !opts.options.quiet {
        tracing::info!(files_downloaded = files.len(), "download completed");
    }

    Ok(files
        .into_iter()
        .map(|file| file.to_string_lossy().to_string())
        .collect())
}
