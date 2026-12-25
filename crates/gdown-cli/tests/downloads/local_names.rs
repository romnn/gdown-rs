//! Checks which local files a download may write to when the remote side picks the name.

use std::sync::atomic::{AtomicBool, Ordering};

use color_eyre::eyre;

use crate::fake_drive::{FakeDrive, Reply};

#[test]
fn a_name_from_the_server_does_not_replace_a_file() -> eyre::Result<()> {
    let drive = FakeDrive::start(|_| Reply::file("notes.txt", "theirs"))?;
    let directory = tempfile::tempdir()?;
    let notes = directory.path().join("notes.txt");
    std::fs::write(&notes, "mine")?;

    let output = drive.gdown(directory.path()).arg("FILE_ID").output()?;
    assert!(!output.status.success());
    assert_eq!(std::fs::read_to_string(&notes)?, "mine");

    let output = drive
        .gdown(directory.path())
        .args(["FILE_ID", "-O"])
        .arg(format!(".{}", std::path::MAIN_SEPARATOR))
        .output()?;
    assert!(!output.status.success());
    assert_eq!(std::fs::read_to_string(&notes)?, "mine");

    // Naming the file is how to ask for a replacement.
    drive
        .gdown(directory.path())
        .args(["FILE_ID", "-O", "notes.txt"])
        .assert()
        .success();
    assert_eq!(std::fs::read_to_string(&notes)?, "theirs");
    Ok(())
}

/// Browsers and other downloaders use names that end in `.part` as well.
#[test]
fn the_partial_file_of_another_program_is_kept() -> eyre::Result<()> {
    let drive = FakeDrive::start(|_| Reply::file("notes.txt", "theirs"))?;
    let directory = tempfile::tempdir()?;
    let part_file = directory.path().join("notes.txt.part");
    std::fs::write(&part_file, "mine")?;

    drive
        .gdown(directory.path())
        .arg("FILE_ID")
        .assert()
        .success();
    assert_eq!(std::fs::read_to_string(&part_file)?, "mine");
    Ok(())
}

/// The file appears between the first request and the one that continues the partial file.
#[test]
fn a_file_created_during_the_transfer_is_kept() -> eyre::Result<()> {
    let directory = tempfile::tempdir()?;
    let notes = directory.path().join("notes.txt");
    std::fs::write(directory.path().join("notes.txt.gdown.part"), "the")?;
    let drive = FakeDrive::start({
        let notes = notes.clone();
        let is_continued = AtomicBool::new(false);
        move |_| {
            if is_continued.swap(true, Ordering::Relaxed) && std::fs::write(&notes, "mine").is_err()
            {
                return Reply::new(500, "cannot create the local file");
            }
            Reply::file("notes.txt", "theirs")
        }
    })?;

    drive
        .gdown(directory.path())
        .args(["FILE_ID", "--continue", "-O"])
        .arg(format!(".{}", std::path::MAIN_SEPARATOR))
        .assert()
        .failure();
    assert_eq!(std::fs::read_to_string(&notes)?, "mine");
    Ok(())
}

#[cfg(unix)]
#[test]
fn a_broken_link_is_not_replaced() -> eyre::Result<()> {
    let drive = FakeDrive::start(|_| Reply::file("notes.txt", "theirs"))?;
    let directory = tempfile::tempdir()?;
    let notes = directory.path().join("notes.txt");
    std::os::unix::fs::symlink("unmounted/notes.txt", &notes)?;

    drive
        .gdown(directory.path())
        .arg("FILE_ID")
        .assert()
        .failure();
    assert!(notes.is_symlink());
    Ok(())
}

#[test]
fn a_folder_download_does_not_replace_a_file() -> eyre::Result<()> {
    let drive = FakeDrive::start(|request| {
        if request.url.contains("/embeddedfolderview") {
            Reply::folder(&[("https://drive.google.com/file/d/FILE_ID/view", "notes.txt")])
        } else {
            Reply::file("notes.txt", "theirs")
        }
    })?;
    let directory = tempfile::tempdir()?;
    let notes = directory.path().join("notes.txt");
    std::fs::write(&notes, "mine")?;
    let download_folder = || {
        let mut command = drive.gdown(directory.path());
        command.args(["FOLDER_ID", "--folder", "-O", "."]);
        command
    };

    let output = download_folder().output()?;
    assert!(!output.status.success());
    assert_eq!(std::fs::read_to_string(&notes)?, "mine");

    // Continuing a download keeps the files that are there.
    download_folder().arg("--continue").assert().success();
    assert_eq!(std::fs::read_to_string(&notes)?, "mine");
    Ok(())
}
