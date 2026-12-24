//! Parses Google Drive URLs, confirmation pages, headers, and folder metadata.

use regex::Regex;
use reqwest::Response;
use scraper::{ElementRef, Html, Selector};
use std::sync::LazyLock;
use url::Url;

use crate::client::sanitize_filename;
use crate::error::{Error, Result};

macro_rules! lazy_regex {
    ($pattern:expr) => {
        LazyLock::new(|| Regex::new($pattern).expect("valid regex literal"))
    };
}

macro_rules! lazy_selector {
    ($selector:expr) => {
        LazyLock::new(|| Selector::parse($selector).expect("valid selector literal"))
    };
}

static UC_EXPORT_RE: LazyLock<Regex> = lazy_regex!(r#"href="(/uc\?export=download[^"]+)""#);
static DOWNLOAD_URL_RE: LazyLock<Regex> = lazy_regex!(r#""downloadUrl":"([^"]+)""#);
static ERROR_SUBCAPTION_RE: LazyLock<Regex> =
    lazy_regex!(r#"<p class="uc-error-subcaption">(.*)</p>"#);
static FOLDER_LISTING: LazyLock<Selector> = lazy_selector!(".flip-entries");
static FOLDER_ENTRY: LazyLock<Selector> = lazy_selector!(".flip-entry");
static FOLDER_ENTRY_NAME: LazyLock<Selector> = lazy_selector!(".flip-entry-title");
static LINK: LazyLock<Selector> = lazy_selector!("a[href]");

/// Returns whether `url_str` is an absolute URL on a supported Google Drive host.
///
/// Only the exact hosts `drive.google.com`, `docs.google.com` and `drive.usercontent.google.com`
/// are recognized.
#[must_use]
pub fn is_google_drive_url(url_str: &str) -> bool {
    Url::parse(url_str).is_ok_and(|url| {
        matches!(
            url.host_str(),
            Some("drive.google.com" | "docs.google.com" | "drive.usercontent.google.com")
        )
    })
}

/// A link to a file or folder on Google Drive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriveLink {
    /// Google Drive identifier of the file or folder.
    pub id: String,
    /// Key that Google requires in addition to the ID of some older items.
    pub resource_key: Option<String>,
    /// Whether the link names a folder.
    ///
    /// A link such as `open?id=ID` does not tell, and counts as a link to a file.
    pub is_folder: bool,
}

impl DriveLink {
    /// Returns the address of one of the Google Drive pages that take an ID, such as `uc`.
    pub(crate) fn url(&self, page: &str) -> String {
        let url = format!("https://drive.google.com/{page}?id={}", self.id);
        append_resource_key(url, self.resource_key.as_deref())
    }
}

/// Parses a link to a file or folder on Google Drive.
///
/// Returns [`None`] for every other URL.
/// That includes the links of Google Docs, Sheets and Slides that already serve an export, such as
/// `export?format=pdf`.
#[must_use]
pub fn parse_url(url_str: &str) -> Option<DriveLink> {
    if !is_google_drive_url(url_str) {
        return None;
    }
    let url = Url::parse(url_str).ok()?;
    let parameter = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };

    let segments: Vec<&str> = url.path().trim_end_matches('/').split('/').collect();
    let (id, is_folder) = match segments.as_slice() {
        [.., "folders", id] => ((*id).to_string(), true),
        [.., "folderview" | "embeddedfolderview"] => (parameter("id")?, true),
        [.., "uc" | "open" | "download"] => (parameter("id")?, false),
        [.., "d", id]
        | [
            ..,
            "d",
            id,
            "edit" | "htmlview" | "mobilebasic" | "present" | "preview" | "view",
        ] => ((*id).to_string(), false),
        _ => return None,
    };
    if id.is_empty() {
        return None;
    }

    Some(DriveLink {
        id,
        resource_key: parameter("resourcekey"),
        is_folder,
    })
}

/// Adds a resource key to a Google Drive URL that has none.
pub(crate) fn append_resource_key(mut url: String, resource_key: Option<&str>) -> String {
    if let Some(resource_key) = resource_key
        && !url.contains("resourcekey=")
    {
        let separator = if url.contains('?') { '&' } else { '?' };
        url = format!("{url}{separator}resourcekey={resource_key}");
    }
    url
}

/// A kind of document that Google Drive exports, because it is not stored as a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Document {
    Text,
    Spreadsheet,
    Presentation,
}

impl Document {
    /// Tells the kind of a document from the address of its page.
    pub(crate) fn from_url(url: &Url) -> Option<Self> {
        url.path_segments()?.find_map(|segment| match segment {
            "document" => Some(Self::Text),
            "spreadsheets" => Some(Self::Spreadsheet),
            "presentation" => Some(Self::Presentation),
            _ => None,
        })
    }

    /// Returns the Office format that a document is exported in by default.
    pub(crate) fn office_format(self) -> &'static str {
        match self {
            Self::Text => "docx",
            Self::Spreadsheet => "xlsx",
            Self::Presentation => "pptx",
        }
    }

    /// Returns the address that exports a document in `format`, or as an Office file by default.
    pub(crate) fn export_url(self, id: &str, format: Option<&str>) -> String {
        let kind = match self {
            Self::Text => "document",
            Self::Spreadsheet => "spreadsheets",
            Self::Presentation => "presentation",
        };
        let format = format.unwrap_or(self.office_format());
        format!("https://docs.google.com/{kind}/d/{id}/export?format={format}")
    }
}

/// Extracts a download URL from a Google Drive confirmation page.
///
/// Link, form, and embedded JSON response shapes are supported.
///
/// # Errors
///
/// Returns an error if the page indicates the file is inaccessible or
/// the download URL cannot be extracted.
pub fn url_from_gdrive_confirmation(contents: &str) -> Result<String> {
    let form_selector = Selector::parse("#download-form")
        .map_err(|e| Error::Parse(format!("failed to parse selector: {e}")))?;
    let input_selector = Selector::parse(r#"input[type="hidden"]"#)
        .map_err(|e| Error::Parse(format!("failed to parse selector: {e}")))?;

    if let Some(caps) = UC_EXPORT_RE.captures(contents)
        && let Some(m) = caps.get(1)
    {
        let url = format!("https://docs.google.com{}", m.as_str());
        let url = url.replace("&amp;", "&");
        return Ok(url);
    }

    let document = Html::parse_document(contents);
    if let Some(form) = document.select(&form_selector).next() {
        let action = form
            .value()
            .attr("action")
            .unwrap_or("")
            .replace("&amp;", "&");

        let parsed = Url::parse(&action).or_else(|_| {
            if action.starts_with('/') {
                Url::parse(&format!("https://docs.google.com{action}"))
            } else {
                Url::parse(&format!("https://docs.google.com/{action}"))
            }
        });

        let mut parsed = parsed.map_err(|e| {
            Error::FileUrlRetrieval(format!("failed to parse form action URL: {e}"))
        })?;

        let mut query_pairs: Vec<(String, String)> = parsed
            .query_pairs()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();

        for input in form.select(&input_selector) {
            if let (Some(name), Some(value)) =
                (input.value().attr("name"), input.value().attr("value"))
            {
                query_pairs.retain(|(k, _)| k != name);
                query_pairs.push((name.to_string(), value.to_string()));
            }
        }

        parsed.query_pairs_mut().clear().extend_pairs(&query_pairs);
        return Ok(parsed.to_string());
    }

    if let Some(caps) = DOWNLOAD_URL_RE.captures(contents)
        && let Some(m) = caps.get(1)
    {
        let url = m.as_str().replace(r"\u003d", "=").replace(r"\u0026", "&");
        return Ok(url);
    }

    if let Some(caps) = ERROR_SUBCAPTION_RE.captures(contents)
        && let Some(m) = caps.get(1)
    {
        return Err(Error::FileUrlRetrieval(m.as_str().to_string()));
    }

    Err(Error::FileUrlRetrieval(
        "Cannot retrieve the public link of the file. \
         You may need to change the permission to \
         'Anyone with the link', or have had many accesses."
            .to_string(),
    ))
}

/// Extracts and sanitizes a filename from a response's `Content-Disposition` header.
///
/// Returns [`None`] when the header is absent, invalid, or unsupported.
#[must_use]
pub fn filename_from_response(response: &Response) -> Option<String> {
    let content_disposition = response.headers().get("Content-Disposition")?;
    let cd_str = content_disposition.to_str().ok()?;
    filename_from_content_disposition(cd_str)
}

/// Extracts and sanitizes a supported `Content-Disposition` filename.
///
/// UTF-8 extended filenames and quoted `attachment` filenames are recognized.
/// Returns [`None`] when neither form is present or URL decoding fails.
#[must_use]
pub fn filename_from_content_disposition(raw: &str) -> Option<String> {
    let decoded = urlencoding::decode(raw).ok()?;

    if let Some((_, rest)) = decoded.split_once("filename*=UTF-8''") {
        let filename = sanitize_filename(rest);
        if !filename.is_empty() {
            return Some(filename);
        }
    }

    if let Some((_, rest)) = decoded.split_once(r#"attachment; filename=""#)
        && let Some((filename, _)) = rest.split_once('"')
    {
        let filename = sanitize_filename(filename);
        if !filename.is_empty() {
            return Some(filename);
        }
    }

    None
}

/// An entry in a Google Drive folder listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntry {
    /// Display name reported by Google Drive.
    pub name: String,
    /// Link that lists or downloads the entry.
    pub link: DriveLink,
    /// Set for a document that has to be exported, and for a stored Office file.
    pub(crate) document: Option<Document>,
}

/// Parses the direct children of a folder from its `embeddedfolderview` page.
///
/// Returns [`None`] when the page is no folder listing, such as the sign-in page that stands in
/// for a private folder, or when an entry cannot be read.
#[must_use]
pub fn parse_folder_page(page: &str) -> Option<Vec<DirEntry>> {
    let page = Html::parse_document(page);
    // The listing of an empty folder has this element too.
    let listing = page.select(&FOLDER_LISTING).next()?;
    listing
        .select(&FOLDER_ENTRY)
        .map(parse_folder_entry)
        .collect()
}

fn parse_folder_entry(entry: ElementRef) -> Option<DirEntry> {
    let name = entry.select(&FOLDER_ENTRY_NAME).next()?;
    let url = entry.select(&LINK).next()?.attr("href")?;
    // Some files open in another Google service, whose links do not tell their ID.
    let link = parse_url(url).or_else(|| {
        Some(DriveLink {
            id: entry.attr("id")?.strip_prefix("entry-")?.to_string(),
            resource_key: None,
            is_folder: false,
        })
    })?;

    Some(DirEntry {
        name: name.text().collect(),
        link,
        document: Url::parse(url).ok().as_ref().and_then(Document::from_url),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use indoc::indoc;

    #[test]
    fn test_parse_url_file_links() {
        for url in [
            "https://drive.google.com/uc?id=FILE_ID",
            "https://drive.google.com/open?id=FILE_ID",
            "https://drive.google.com/a/school.example/uc?id=FILE_ID&export=download",
            "https://drive.usercontent.google.com/download?id=FILE_ID&export=download",
            "https://drive.google.com/file/d/FILE_ID",
            "https://drive.google.com/file/d/FILE_ID/",
            "https://drive.google.com/file/d/FILE_ID/view?usp=sharing",
            "https://drive.google.com/file/d/FILE_ID/preview",
            "https://drive.google.com/file/u/0/d/FILE_ID/view",
            "https://docs.google.com/document/d/FILE_ID/edit#heading=h.1",
            "https://docs.google.com/spreadsheets/d/FILE_ID/htmlview",
            "https://docs.google.com/presentation/u/1/d/FILE_ID/view",
            "https://docs.google.com/presentation/d/FILE_ID/present?slide=id.p",
        ] {
            assert_eq!(
                parse_url(url),
                Some(DriveLink {
                    id: "FILE_ID".to_string(),
                    resource_key: None,
                    is_folder: false,
                }),
                "{url}"
            );
        }
    }

    #[test]
    fn test_parse_url_folder_links() {
        for url in [
            "https://drive.google.com/drive/folders/FOLDER_ID?resourcekey=KEY",
            "https://drive.google.com/drive/u/0/folders/FOLDER_ID?usp=sharing&resourcekey=KEY",
            "https://drive.google.com/embeddedfolderview?id=FOLDER_ID&resourcekey=KEY#list",
        ] {
            assert_eq!(
                parse_url(url),
                Some(DriveLink {
                    id: "FOLDER_ID".to_string(),
                    resource_key: Some("KEY".to_string()),
                    is_folder: true,
                }),
                "{url}"
            );
        }
    }

    #[test]
    fn test_parse_url_other_links() {
        for url in [
            "https://files.example/uc?id=FILE_ID",
            // Google serves more than files from Drive below this domain.
            "https://lh3.googleusercontent.com/d/FILE_ID=w1000",
            "https://drive.google.com/drive/my-drive",
            "https://drive.google.com/uc?id=",
            // These serve an export and lose their format when only the ID is used.
            "https://docs.google.com/document/d/FILE_ID/export?format=pdf",
            "https://docs.google.com/spreadsheets/d/e/PUBLISHED_ID/pub?output=csv",
        ] {
            assert_eq!(parse_url(url), None, "{url}");
        }
    }

    #[test]
    fn test_is_google_drive_url() {
        assert!(is_google_drive_url("https://drive.google.com/uc?id=abc"));
        assert!(is_google_drive_url(
            "https://docs.google.com/document/d/abc/view"
        ));
        assert!(!is_google_drive_url("https://example.com/file"));
        assert!(!is_google_drive_url("https://google.com/drive"));
    }

    #[test]
    fn test_gdrive_confirmation_uc_export() {
        let html = r#"<a href="/uc?export=download&amp;id=ABCDEF&amp;confirm=t">Download</a>"#;
        let url = url_from_gdrive_confirmation(html).unwrap();
        assert!(url.starts_with("https://docs.google.com/uc?export=download"));
        assert!(url.contains("id=ABCDEF"));
        assert!(!url.contains("&amp;"));
    }

    #[test]
    fn test_gdrive_confirmation_download_url_json() {
        let html = r#"something "downloadUrl":"https://example.com/dl\u003did\u0026tok" else"#;
        let url = url_from_gdrive_confirmation(html).unwrap();
        assert_eq!(url, "https://example.com/dl=id&tok");
    }

    #[test]
    fn test_gdrive_confirmation_error_subcaption() {
        let html = r#"<p class="uc-error-subcaption">Sorry, quota exceeded</p>"#;
        let result = url_from_gdrive_confirmation(html);
        assert!(result.is_err());
        if let Err(Error::FileUrlRetrieval(msg)) = result {
            assert!(msg.contains("Sorry, quota exceeded"));
        }
    }

    #[test]
    fn test_gdrive_confirmation_empty_page() {
        let html = "<html><body>Nothing useful here</body></html>";
        let result = url_from_gdrive_confirmation(html);
        assert!(result.is_err());
        if let Err(Error::FileUrlRetrieval(msg)) = result {
            assert!(msg.contains("Cannot retrieve the public link"));
        }
    }

    #[test]
    fn test_gdrive_confirmation_download_form() {
        let html = concat!(
            r#"<form id="download-form" action="https://drive.usercontent.google.com/download?id=FILEID&amp;export=download">"#,
            r#"<input type="hidden" name="confirm" value="t">"#,
            r#"<input type="hidden" name="uuid" value="abc-123">"#,
            r#"</form>"#
        );
        let url = url_from_gdrive_confirmation(html).unwrap();
        assert!(url.contains("id=FILEID"));
        assert!(url.contains("confirm=t"));
        assert!(url.contains("uuid=abc-123"));
    }

    #[test]
    fn test_parse_folder_page() {
        let page = indoc! {r#"
            <title>shared</title>
            <div class="flip-entries">
              <div class="flip-entry" id="entry-FOLDER_ID" tabindex="0" role="link">
                <div class="flip-entry-info">
                  <a href="https://drive.google.com/drive/folders/FOLDER_ID" target="_blank">
                    <div class="flip-entry-title">Q1/Q2</div>
                  </a>
                </div>
                <div class="flip-entry-last-modified"><div>10/29/20</div></div>
              </div>
              <div class="flip-entry" id="entry-FILE_ID">
                <a href="https://drive.google.com/file/d/FILE_ID/view?usp=drive_web&amp;resourcekey=KEY">
                  <div class="flip-entry-title">this &amp; that.txt</div>
                </a>
              </div>
              <div class="flip-entry" id="entry-SHEET_ID">
                <a href="https://docs.google.com/spreadsheets/d/SHEET_ID/edit?usp=drive_web">
                  <div class="flip-entry-title">Budget</div>
                </a>
              </div>
              <div class="flip-entry" id="entry-NOTEBOOK_ID">
                <a href="https://notebooks.example/drive/NOTEBOOK_ID">
                  <div class="flip-entry-title">analysis.ipynb</div>
                </a>
              </div>
            </div>
        "#};
        let link = |id: &str| DriveLink {
            id: id.to_string(),
            resource_key: None,
            is_folder: false,
        };

        assert_eq!(
            parse_folder_page(page),
            Some(vec![
                DirEntry {
                    name: "Q1/Q2".to_string(),
                    link: DriveLink {
                        is_folder: true,
                        ..link("FOLDER_ID")
                    },
                    document: None,
                },
                DirEntry {
                    name: "this & that.txt".to_string(),
                    link: DriveLink {
                        resource_key: Some("KEY".to_string()),
                        ..link("FILE_ID")
                    },
                    document: None,
                },
                DirEntry {
                    name: "Budget".to_string(),
                    link: link("SHEET_ID"),
                    document: Some(Document::Spreadsheet),
                },
                DirEntry {
                    name: "analysis.ipynb".to_string(),
                    link: link("NOTEBOOK_ID"),
                    document: None,
                },
            ])
        );
    }

    #[test]
    fn test_parse_folder_page_without_entries() {
        assert_eq!(
            parse_folder_page(r#"<div class="flip-entries"></div>"#),
            Some(Vec::new())
        );
        assert_eq!(parse_folder_page("<title>Sign in</title>"), None);
        assert_eq!(
            parse_folder_page(
                r#"<div class="flip-entries"><div class="flip-entry">unknown</div></div>"#
            ),
            None
        );
    }

    #[test]
    fn test_filename_from_content_disposition_utf8() {
        let cd = "attachment; filename*=UTF-8''my%20file.txt";
        assert_eq!(
            filename_from_content_disposition(cd),
            Some("my file.txt".to_string())
        );
    }

    #[test]
    fn test_filename_from_content_disposition_quoted() {
        let cd = r#"attachment; filename="report.pdf""#;
        assert_eq!(
            filename_from_content_disposition(cd),
            Some("report.pdf".to_string())
        );
    }

    #[test]
    fn test_filename_from_content_disposition_sanitizes() {
        let cd = r#"attachment; filename="../../etc/passwd""#;
        assert_eq!(
            filename_from_content_disposition(cd),
            Some(".._.._etc_passwd".to_string())
        );
    }

    #[test]
    fn test_filename_from_content_disposition_none() {
        assert!(filename_from_content_disposition("inline").is_none());
        assert!(filename_from_content_disposition("").is_none());
    }

    #[test]
    fn test_filename_from_content_disposition_url_encoded() {
        let cd = "attachment; filename*=UTF-8''hello%20world%21.txt";
        assert_eq!(
            filename_from_content_disposition(cd),
            Some("hello world!.txt".to_string())
        );
    }
}
