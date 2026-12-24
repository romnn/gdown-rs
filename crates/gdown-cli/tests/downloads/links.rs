//! Checks what a link downloads, and which pages Google Drive may put in front of a file.

use std::time::Duration;

use color_eyre::eyre;
use indoc::indoc;

use crate::fake_drive::{FakeDrive, Reply, Request};

const DOWNLOAD_URL: &str = "https://drive.google.com/uc?id=FILE_ID";
const CONFIRMATION_PAGE: &str = indoc! {r#"
    <title>Google Drive - Virus scan warning</title>
    <form id="download-form" action="https://drive.usercontent.google.com/download">
    <input type="hidden" name="id" value="FILE_ID">
    <input type="hidden" name="confirm" value="t">
    </form>
"#};

/// Serves a file for its ID and a web page for everything else, as Google does.
fn serve_file(request: &Request) -> Reply {
    if request.url == DOWNLOAD_URL {
        Reply::file("report.pdf", "content")
    } else {
        Reply::html("<title>report.pdf - Google Drive</title>")
    }
}

#[test]
fn every_link_with_a_file_id_downloads_the_file() -> eyre::Result<()> {
    let drive = FakeDrive::start(serve_file)?;
    for link in [
        "https://drive.google.com/file/d/FILE_ID/view?usp=sharing",
        "https://drive.google.com/file/d/FILE_ID/preview",
        "https://drive.google.com/open?id=FILE_ID",
        "https://drive.usercontent.google.com/download?id=FILE_ID&export=download",
    ] {
        let directory = tempfile::tempdir()?;
        drive.gdown(directory.path()).arg(link).assert().success();
        assert_eq!(
            std::fs::read_to_string(directory.path().join("report.pdf"))?,
            "content",
            "{link}"
        );
    }
    Ok(())
}

#[test]
fn a_folder_link_downloads_the_folder() -> eyre::Result<()> {
    let drive = FakeDrive::start(|request| {
        if request.url == "https://drive.google.com/embeddedfolderview?id=FOLDER_ID" {
            Reply::folder(&[("https://drive.google.com/file/d/FILE_ID/view", "report.pdf")])
        } else {
            serve_file(request)
        }
    })?;
    let directory = tempfile::tempdir()?;

    drive
        .gdown(directory.path())
        .args([
            "https://drive.google.com/drive/folders/FOLDER_ID?usp=sharing",
            "-O",
            "out",
        ])
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(directory.path().join("out/report.pdf"))?,
        "content"
    );
    Ok(())
}

#[test]
fn a_drive_link_without_an_id_is_an_error() -> eyre::Result<()> {
    let drive = FakeDrive::start(serve_file)?;
    let directory = tempfile::tempdir()?;

    drive
        .gdown(directory.path())
        .arg("https://drive.google.com/drive/my-drive")
        .assert()
        .failure();
    assert_eq!(std::fs::read_dir(directory.path())?.count(), 0);
    Ok(())
}

#[test]
fn an_export_link_keeps_its_format() -> eyre::Result<()> {
    let link = "https://docs.google.com/spreadsheets/d/FILE_ID/export?format=csv";
    let drive = FakeDrive::start(move |request| {
        if request.url == link {
            Reply::file("budget.csv", "a,b")
        } else {
            Reply::new(404, "")
        }
    })?;
    let directory = tempfile::tempdir()?;

    drive.gdown(directory.path()).arg(link).assert().success();
    assert_eq!(
        std::fs::read_to_string(directory.path().join("budget.csv"))?,
        "a,b"
    );
    Ok(())
}

#[test]
fn a_shared_html_file_is_downloaded() -> eyre::Result<()> {
    let drive = FakeDrive::start(|_| {
        Reply::html("<title>Report</title>")
            .header(r#"Content-Disposition: attachment; filename="report.html""#)
    })?;
    let directory = tempfile::tempdir()?;

    drive
        .gdown(directory.path())
        .arg("FILE_ID")
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(directory.path().join("report.html"))?,
        "<title>Report</title>"
    );
    Ok(())
}

#[test]
fn a_confirmation_page_leads_to_the_file() -> eyre::Result<()> {
    let drive = FakeDrive::start(|request| {
        if request.url.contains("confirm=t") {
            Reply::file("large.bin", "content")
        } else {
            Reply::html(CONFIRMATION_PAGE)
        }
    })?;
    let directory = tempfile::tempdir()?;

    drive
        .gdown(directory.path())
        .arg("FILE_ID")
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(directory.path().join("large.bin"))?,
        "content"
    );
    Ok(())
}

#[test]
fn a_second_confirmation_page_is_an_error() -> eyre::Result<()> {
    let drive = FakeDrive::start(|_| Reply::html(CONFIRMATION_PAGE))?;
    let directory = tempfile::tempdir()?;

    let output = drive
        .gdown(directory.path())
        .arg("FILE_ID")
        .timeout(Duration::from_secs(30))
        .output()?;
    // A timeout leaves no exit code.
    assert_eq!(output.status.code(), Some(1));
    assert_eq!(std::fs::read_dir(directory.path())?.count(), 0);
    Ok(())
}

#[test]
fn a_document_is_exported_in_the_requested_format() -> eyre::Result<()> {
    let drive = FakeDrive::start(|request| match request.url.as_str() {
        "https://drive.google.com/open?id=FILE_ID" => {
            Reply::new(302, "").header("Location: https://docs.google.com/document/d/FILE_ID/edit")
        }
        "https://docs.google.com/document/d/FILE_ID/edit" => {
            Reply::html("<title>Notes - Google Docs</title>")
        }
        "https://docs.google.com/document/d/FILE_ID/export?format=pdf" => {
            Reply::file("Notes.pdf", "exported")
        }
        // Google does not serve a document as a file.
        _ => Reply::new(404, ""),
    })?;
    let directory = tempfile::tempdir()?;

    drive
        .gdown(directory.path())
        .args(["FILE_ID", "--format", "pdf"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(directory.path().join("Notes.pdf"))?,
        "exported"
    );
    Ok(())
}
