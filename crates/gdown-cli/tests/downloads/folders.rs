//! Checks which files a folder download leaves on disk, and under which names.

use std::path::Path;

use color_eyre::eyre;

use crate::fake_drive::{FakeDrive, Reply, Request};

/// Serves one folder, and files whose content is their ID.
fn serve_folder(
    entries: &[(&str, &str)],
) -> impl Fn(&Request) -> Reply + Send + Sync + 'static + use<> {
    let listing = Reply::folder(entries);
    move |request| {
        if request.url == "https://drive.google.com/embeddedfolderview?id=FOLDER_ID" {
            return listing.clone();
        }
        match request.url.strip_prefix("https://drive.google.com/uc?id=") {
            Some(id) => Reply::file("name-in-the-response", id),
            None => Reply::new(404, ""),
        }
    }
}

fn download_folder(drive: &FakeDrive, directory: &Path) -> assert_cmd::Command {
    let mut command = drive.gdown(directory);
    command.args(["FOLDER_ID", "--folder", "-O", "out"]);
    command
}

/// Returns the paths and contents of all files below `directory`, sorted by path.
fn read_files(directory: &Path) -> eyre::Result<Vec<(String, String)>> {
    let mut files = Vec::new();
    let mut pending = vec![directory.to_path_buf()];
    while let Some(parent) = pending.pop() {
        for entry in std::fs::read_dir(parent)? {
            let path = entry?.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            let name = path.strip_prefix(directory)?.to_string_lossy();
            files.push((name.replace('\\', "/"), std::fs::read_to_string(&path)?));
        }
    }
    files.sort();
    Ok(files)
}

fn file(name: &str, content: &str) -> (String, String) {
    (name.to_string(), content.to_string())
}

#[test]
fn a_page_without_a_listing_is_an_error() -> eyre::Result<()> {
    let drive = FakeDrive::start(|_| Reply::html("<title>Sign in</title>"))?;
    let directory = tempfile::tempdir()?;

    download_folder(&drive, directory.path()).assert().failure();
    assert!(!directory.path().join("out").exists());
    Ok(())
}

/// The page that a browser shows for a folder contains at most 50 entries.
#[test]
fn a_large_folder_is_downloaded_completely() -> eyre::Result<()> {
    let entries: Vec<(String, String)> = (0..60)
        .map(|id| {
            (
                format!("https://drive.google.com/file/d/{id}/view"),
                format!("{id}.bin"),
            )
        })
        .collect();
    let entries: Vec<(&str, &str)> = entries
        .iter()
        .map(|(link, name)| (link.as_str(), name.as_str()))
        .collect();
    let drive = FakeDrive::start(serve_folder(&entries))?;
    let directory = tempfile::tempdir()?;

    download_folder(&drive, directory.path()).assert().success();
    assert_eq!(read_files(&directory.path().join("out"))?.len(), 60);
    Ok(())
}

#[test]
fn an_empty_subfolder_is_created() -> eyre::Result<()> {
    let drive = FakeDrive::start(|request| {
        if request.url.contains("FOLDER_ID") {
            Reply::folder(&[("https://drive.google.com/drive/folders/EMPTY_ID", "empty")])
        } else {
            Reply::folder(&[])
        }
    })?;
    let directory = tempfile::tempdir()?;

    download_folder(&drive, directory.path()).assert().success();
    assert!(directory.path().join("out/empty").is_dir());
    Ok(())
}

#[test]
fn a_file_that_fails_does_not_stop_the_others() -> eyre::Result<()> {
    let drive = FakeDrive::start(serve_folder(&[
        ("https://drive.google.com/file/d/A/view", "a.bin"),
        (
            "https://drive.google.com/drive/folders/PRIVATE_ID",
            "private",
        ),
        ("https://drive.google.com/file/d/B/view", "b.bin"),
    ]))?;
    let directory = tempfile::tempdir()?;

    let output = download_folder(&drive, directory.path()).output()?;
    assert!(!output.status.success());
    let log = String::from_utf8(output.stderr)?;
    assert!(log.contains(&format!(
        "could not download {}",
        Path::new("out").join("private").display()
    )));
    assert_eq!(
        read_files(&directory.path().join("out"))?,
        [file("a.bin", "A"), file("b.bin", "B")]
    );
    Ok(())
}

#[test]
fn a_slash_in_a_name_becomes_part_of_the_file_name() -> eyre::Result<()> {
    let drive = FakeDrive::start(serve_folder(&[(
        "https://drive.google.com/file/d/A/view",
        "Q1/Q2 report.pdf",
    )]))?;
    let directory = tempfile::tempdir()?;

    download_folder(&drive, directory.path()).assert().success();
    assert_eq!(
        read_files(&directory.path().join("out"))?,
        [file("Q1_Q2 report.pdf", "A")]
    );
    Ok(())
}

/// Names that differ only in case are one file on macOS and Windows, so they count as equal.
/// A document counts with the extension that it gets.
#[test]
fn files_with_the_same_name_are_all_kept() -> eyre::Result<()> {
    let drive = FakeDrive::start(serve_folder(&[
        ("https://drive.google.com/file/d/A/view", "report.pdf"),
        ("https://drive.google.com/file/d/B/view", "Report.pdf"),
        ("https://drive.google.com/file/d/C/view", "other.pdf"),
        ("https://docs.google.com/document/d/D/edit", "plan"),
        ("https://drive.google.com/file/d/E/view", "plan.docx"),
    ]))?;
    let directory = tempfile::tempdir()?;
    let expected = [
        file("A/report.pdf", "A"),
        file("B/Report.pdf", "B"),
        file("D/name-in-the-response", "D"),
        file("E/plan.docx", "E"),
        file("other.pdf", "C"),
    ];

    download_folder(&drive, directory.path()).assert().success();
    assert_eq!(read_files(&directory.path().join("out"))?, expected);

    // Continuing finds every file under the same name again.
    download_folder(&drive, directory.path())
        .arg("--continue")
        .assert()
        .success();
    assert_eq!(read_files(&directory.path().join("out"))?, expected);
    Ok(())
}

/// A stored Office file opens at the same address as a document, but keeps its content and name.
#[test]
fn documents_get_the_extension_of_their_format() -> eyre::Result<()> {
    let drive = FakeDrive::start(|request| match request.url.as_str() {
        "https://drive.google.com/embeddedfolderview?id=FOLDER_ID" => Reply::folder(&[
            ("https://drive.google.com/file/d/FILE_ID/view", "Notes"),
            ("https://docs.google.com/document/d/DOC_ID/edit", "Notes"),
            (
                "https://docs.google.com/document/d/STORED_ID/edit",
                "report.docx",
            ),
        ]),
        "https://drive.google.com/uc?id=FILE_ID" => Reply::file("Notes", "a file"),
        "https://drive.google.com/uc?id=STORED_ID" => Reply::file("report.docx", "stored"),
        "https://drive.google.com/open?id=DOC_ID" => {
            Reply::new(302, "").header("Location: https://docs.google.com/document/d/DOC_ID/edit")
        }
        "https://docs.google.com/document/d/DOC_ID/edit" => Reply::html("<title>Notes</title>"),
        "https://docs.google.com/document/d/DOC_ID/export?format=docx" => {
            Reply::file("Notes.docx", "exported as docx")
        }
        "https://docs.google.com/document/d/DOC_ID/export?format=pdf" => {
            Reply::file("Notes.pdf", "exported as pdf")
        }
        _ => Reply::new(404, ""),
    })?;

    // The file that has the listed name of the document does not count as the document.
    let directory = tempfile::tempdir()?;
    std::fs::create_dir(directory.path().join("out"))?;
    std::fs::write(directory.path().join("out/Notes"), "a file")?;
    download_folder(&drive, directory.path())
        .arg("--continue")
        .assert()
        .success();
    assert_eq!(
        read_files(&directory.path().join("out"))?,
        [
            file("Notes", "a file"),
            file("Notes.docx", "exported as docx"),
            file("report.docx", "stored"),
        ]
    );

    let directory = tempfile::tempdir()?;
    download_folder(&drive, directory.path())
        .args(["--format", "pdf"])
        .assert()
        .success();
    assert_eq!(
        read_files(&directory.path().join("out"))?,
        [
            file("Notes", "a file"),
            file("Notes.pdf", "exported as pdf"),
            file("report.docx", "stored"),
        ]
    );
    Ok(())
}
