//! Checks which local files a download may write to when the remote side picks the name.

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

#[test]
fn a_folder_download_does_not_replace_a_file() -> eyre::Result<()> {
    let drive = FakeDrive::start(|request| {
        if request.url.contains("/drive/folders/") {
            Reply::folder(&[("FILE_ID", "notes.txt")])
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
