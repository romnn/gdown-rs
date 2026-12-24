//! Parses Google Drive URLs, confirmation pages, headers, and folder metadata.

use regex::Regex;
use reqwest::Response;
use scraper::{Html, Selector};
use std::sync::LazyLock;
use url::Url;

use crate::client::sanitize_filename;
use crate::error::{Error, Result};

macro_rules! lazy_regex {
    ($pattern:expr) => {
        LazyLock::new(|| Regex::new($pattern).expect("valid regex literal"))
    };
}

static UC_EXPORT_RE: LazyLock<Regex> = lazy_regex!(r#"href="(/uc\?export=download[^"]+)""#);
static DOWNLOAD_URL_RE: LazyLock<Regex> = lazy_regex!(r#""downloadUrl":"([^"]+)""#);
static ERROR_SUBCAPTION_RE: LazyLock<Regex> =
    lazy_regex!(r#"<p class="uc-error-subcaption">(.*)</p>"#);
static DRIVE_STRING_RE: LazyLock<Regex> = lazy_regex!(r"'((?:[^'\\]|\\.)*)'");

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

    /// Returns the address that exports a document in `format`, or as an Office file by default.
    pub(crate) fn export_url(self, id: &str, format: Option<&str>) -> String {
        let (kind, office_format) = match self {
            Self::Text => ("document", "docx"),
            Self::Spreadsheet => ("spreadsheets", "xlsx"),
            Self::Presentation => ("presentation", "pptx"),
        };
        let format = format.unwrap_or(office_format);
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

/// A direct child entry parsed from a Google Drive folder page.
#[derive(Debug, Clone)]
pub struct FolderChild {
    /// Google Drive identifier of the child entry.
    pub id: String,
    /// Display name of the child entry.
    pub name: String,
    /// MIME type reported for the child entry.
    pub mime_type: String,
}

/// Metadata and direct children parsed from a Google Drive folder page.
#[derive(Debug, Clone)]
pub struct ParsedFolderPage {
    /// Folder ID extracted from the requested URL.
    pub folder_id: String,
    /// Folder display name extracted from the page title.
    pub folder_name: String,
    /// Well-formed direct child entries found in the embedded metadata.
    pub children: Vec<FolderChild>,
}

/// Parses folder metadata and direct children from a Google Drive folder page.
///
/// Embedded entries missing an ID, name, or MIME type are skipped.
///
/// # Errors
///
/// Returns an error if the page does not contain expected Google Drive
/// folder metadata, or if the metadata cannot be parsed.
pub fn parse_folder_page(url: &str, content: &str) -> Result<ParsedFolderPage> {
    let document = Html::parse_document(content);

    let encoded_data = extract_drive_ivd(&document)?;
    let decoded = decode_unicode_escapes(&encoded_data);
    let folder_arr: serde_json::Value = serde_json::from_str(&decoded)?;

    let folder_contents: Vec<serde_json::Value> = folder_arr
        .get(0)
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    let title_selector =
        Selector::parse("title").map_err(|e| Error::Parse(format!("invalid selector: {e}")))?;
    let title_text = document
        .select(&title_selector)
        .next()
        .map(|t| t.text().collect::<String>())
        .unwrap_or_default();

    let sep = "\u{00a0}-\u{00a0}";
    let folder_name = if let Some(pos) = title_text.rfind(sep) {
        title_text[..pos].to_string()
    } else if let Some(pos) = title_text.rfind(" - ") {
        title_text[..pos].to_string()
    } else {
        return Err(Error::Parse(format!(
            "folder name cannot be extracted from: {title_text}"
        )));
    };

    let folder_id = Url::parse(url)
        .ok()
        .and_then(|u| {
            u.path_segments()
                .and_then(|mut s| s.next_back())
                .map(std::string::ToString::to_string)
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            url.rsplit('/')
                .next()
                .and_then(|s| s.split('?').next())
                .unwrap_or("")
                .to_string()
        });

    let mut children = Vec::new();
    for entry in &folder_contents {
        if let Some(arr) = entry.as_array() {
            let child_id = arr.first().and_then(|v| v.as_str());
            let child_name = arr.get(2).and_then(|v| v.as_str());
            let child_type = arr.get(3).and_then(|v| v.as_str());

            if let (Some(id), Some(name), Some(mime)) = (child_id, child_name, child_type) {
                children.push(FolderChild {
                    id: id.to_string(),
                    name: name.to_string(),
                    mime_type: mime.to_string(),
                });
            }
        }
    }

    Ok(ParsedFolderPage {
        folder_id,
        folder_name,
        children,
    })
}

fn extract_drive_ivd(document: &Html) -> Result<String> {
    let script_selector =
        Selector::parse("script").map_err(|e| Error::Parse(format!("invalid selector: {e}")))?;

    for script in document.select(&script_selector) {
        let inner_html = script.inner_html();
        if !inner_html.contains("_DRIVE_ivd") {
            continue;
        }

        let strings: Vec<String> = DRIVE_STRING_RE
            .captures_iter(&inner_html)
            .filter_map(|c| c.get(1).map(|m| m.as_str().to_string()))
            .collect();

        for (idx, s) in strings.iter().enumerate() {
            if s != "_DRIVE_ivd" {
                continue;
            }

            for candidate in strings.iter().skip(idx.saturating_add(1)) {
                let decoded = decode_unicode_escapes(candidate);
                let parsed: serde_json::Value = match serde_json::from_str(&decoded) {
                    Ok(v) => v,
                    Err(_) => continue,
                };

                if parsed.get(0).and_then(|v| v.as_array()).is_some() {
                    return Ok(candidate.clone());
                }
            }
        }
    }

    Err(Error::Parse(
        "Cannot retrieve the folder information from the link. \
         You may need to change the permission to \
         'Anyone with the link', or have had many accesses."
            .to_string(),
    ))
}

fn decode_unicode_escapes(s: &str) -> String {
    let mut result = String::with_capacity(s.len());
    let mut chars = s.chars();

    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('x') => {
                    let mut hex = String::new();
                    if let Some(h1) = chars.next() {
                        hex.push(h1);
                    }
                    if let Some(h2) = chars.next() {
                        hex.push(h2);
                    }
                    if let Ok(code) = u8::from_str_radix(&hex, 16) {
                        result.push(code as char);
                    } else {
                        result.push('\\');
                        result.push('x');
                        result.push_str(&hex);
                    }
                }
                Some('u') => {
                    let mut hex = String::new();
                    for _ in 0..4 {
                        if let Some(h) = chars.next() {
                            hex.push(h);
                        }
                    }
                    if let Ok(code) = u32::from_str_radix(&hex, 16) {
                        if let Some(c) = char::from_u32(code) {
                            result.push(c);
                        }
                    } else {
                        result.push('\\');
                        result.push('u');
                        result.push_str(&hex);
                    }
                }
                Some('n') => result.push('\n'),
                Some('r') => result.push('\r'),
                Some('t') => result.push('\t'),
                Some('\\') | None => result.push('\\'),
                Some('\'') => result.push('\''),
                Some('"') => result.push('"'),
                Some('/') => result.push('/'),
                Some(other) => {
                    result.push('\\');
                    result.push(other);
                }
            }
        } else {
            result.push(ch);
        }
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn test_decode_unicode_escapes_hex() {
        assert_eq!(decode_unicode_escapes(r"\x5b\x5d"), "[]");
        assert_eq!(decode_unicode_escapes(r"\x22hello\x22"), r#""hello""#);
    }

    #[test]
    fn test_decode_unicode_escapes_unicode() {
        assert_eq!(decode_unicode_escapes(r"\u0041"), "A");
        assert_eq!(decode_unicode_escapes(r"\u00e9"), "é");
    }

    #[test]
    fn test_decode_unicode_escapes_special() {
        assert_eq!(decode_unicode_escapes(r"\n"), "\n");
        assert_eq!(decode_unicode_escapes(r"\r"), "\r");
        assert_eq!(decode_unicode_escapes(r"\t"), "\t");
        assert_eq!(decode_unicode_escapes(r"\\"), r"\");
        assert_eq!(decode_unicode_escapes(r"\'"), "'");
        assert_eq!(decode_unicode_escapes(r#"\""#), r#"""#);
        assert_eq!(decode_unicode_escapes(r"\/"), "/");
    }

    #[test]
    fn test_decode_unicode_escapes_passthrough() {
        assert_eq!(decode_unicode_escapes("plain text"), "plain text");
        assert_eq!(decode_unicode_escapes(r"\z"), r"\z");
    }

    #[test]
    fn test_decode_unicode_escapes_malformed() {
        assert_eq!(decode_unicode_escapes(r"\xZZ"), r"\xZZ");
        assert_eq!(decode_unicode_escapes(r"\uZZZZ"), r"\uZZZZ");
    }

    #[test]
    fn test_parse_folder_page() {
        let html_path = concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/folder-page-sample.html"
        );
        let content = std::fs::read_to_string(html_path).unwrap();
        let folder_url = "https://drive.google.com/drive/folders/1KpLl_1tcK0eeehzN980zbG-3M2nhbVks";

        let parsed = parse_folder_page(folder_url, &content).unwrap();

        assert_eq!(parsed.folder_id, "1KpLl_1tcK0eeehzN980zbG-3M2nhbVks");
        assert_eq!(parsed.folder_name, "gdown_folder_test");
        assert_eq!(parsed.children.len(), 5);

        let ids: Vec<&str> = parsed.children.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(
            ids,
            vec![
                // spellcheck:ignore-start
                "1aMZqPaU03E7XOQNXtjSCdguRHBaIQ82m",
                "1hVAxfM7_doToqQ24eVd65cgiaoLi0TtO",
                "1Z2VYnXb01h-3uvEptoQ48Fo__eAn0wc1",
                "14xzOzvKjP0at07jfonV7qVrTKoctFijz",
                "1wlapSEt6N9Ayf7fzCTOkra_4GIg-cqeD",
                // spellcheck:ignore-end
            ]
        );

        let names: Vec<&str> = parsed.children.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "directory-0",
                "directory-1",
                "fractal.jpg",
                "this is a file.txt",
                "tux.jpg",
            ]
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
