//! Checks what ends up on disk when a transfer fails, resumes, or goes into a directory.

use color_eyre::eyre;

use crate::fake_drive::{FakeDrive, Reply, Request};

const CONTENT: &str = "0123456789";

/// Serves [`CONTENT`] and the rest of it after any byte.
fn serve_ranges(request: &Request) -> Reply {
    let Some(start) = request.range_start else {
        return Reply::file("data.bin", CONTENT);
    };
    match CONTENT.get(start..) {
        None | Some("") => Reply::new(416, "no such range"),
        Some(rest) => {
            let last = CONTENT.len() - 1;
            Reply::new(206, rest).header(&format!(
                "Content-Range: bytes {start}-{last}/{}",
                CONTENT.len()
            ))
        }
    }
}

#[test]
fn an_error_response_is_not_saved() -> eyre::Result<()> {
    let drive = FakeDrive::start(|_| Reply::new(404, "not found"))?;
    let directory = tempfile::tempdir()?;
    let output = directory.path().join("out.zip");
    std::fs::write(&output, "from an earlier run")?;

    drive
        .gdown(directory.path())
        .args(["http://files.example/missing.zip", "-O", "out.zip"])
        .assert()
        .failure();
    assert_eq!(std::fs::read_to_string(&output)?, "from an earlier run");
    Ok(())
}

#[test]
fn continue_appends_the_rest_to_the_partial_file() -> eyre::Result<()> {
    let drive = FakeDrive::start(serve_ranges)?;
    let directory = tempfile::tempdir()?;
    // Letters show that these bytes were kept instead of downloaded again.
    std::fs::write(directory.path().join("out.bin.gdown.part"), "abcde")?;

    drive
        .gdown(directory.path())
        .args(["FILE_ID", "-O", "out.bin", "--continue"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(directory.path().join("out.bin"))?,
        "abcde56789"
    );
    assert!(!directory.path().join("out.bin.gdown.part").exists());
    Ok(())
}

#[test]
fn continue_keeps_the_partial_file_when_the_rest_does_not_come() -> eyre::Result<()> {
    let replies: [fn() -> Reply; 2] = [
        || Reply::new(503, "try again later"),
        // The file has ten bytes, so this is not all of the rest.
        || Reply::new(206, "56").header("Content-Range: bytes 5-6/10"),
    ];
    for reply in replies {
        let drive = FakeDrive::start(move |request| match request.range_start {
            None => Reply::file("data.bin", CONTENT),
            Some(_) => reply(),
        })?;
        let directory = tempfile::tempdir()?;
        let part_file = directory.path().join("out.bin.gdown.part");
        std::fs::write(&part_file, "01234")?;

        drive
            .gdown(directory.path())
            .args(["FILE_ID", "-O", "out.bin", "--continue"])
            .assert()
            .failure();
        assert_eq!(std::fs::read_to_string(&part_file)?, "01234");
        assert!(!directory.path().join("out.bin").exists());
    }
    Ok(())
}

#[test]
fn continue_finishes_a_partial_file_that_has_every_byte() -> eyre::Result<()> {
    let drive = FakeDrive::start(serve_ranges)?;
    let directory = tempfile::tempdir()?;
    // Letters show that these bytes were kept instead of downloaded again.
    std::fs::write(directory.path().join("out.bin.gdown.part"), "abcdefghij")?;

    drive
        .gdown(directory.path())
        .args(["FILE_ID", "-O", "out.bin", "--continue"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(directory.path().join("out.bin"))?,
        "abcdefghij"
    );
    Ok(())
}

#[test]
fn continue_skips_a_finished_file_without_a_request() -> eyre::Result<()> {
    let drive = FakeDrive::start(|_| Reply::new(503, "try again later"))?;
    let directory = tempfile::tempdir()?;
    std::fs::write(directory.path().join("out.bin"), CONTENT)?;

    drive
        .gdown(directory.path())
        .args(["FILE_ID", "-O", "out.bin", "--continue"])
        .assert()
        .success();
    Ok(())
}

#[test]
fn continue_ignores_the_partial_file_of_another_download() -> eyre::Result<()> {
    let drive = FakeDrive::start(serve_ranges)?;
    let directory = tempfile::tempdir()?;
    let other = directory.path().join("model.bin.gdown.part");
    std::fs::write(&other, "other")?;

    drive
        .gdown(directory.path())
        .args(["FILE_ID", "-O", "./model", "--continue"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(directory.path().join("model"))?,
        CONTENT
    );
    assert_eq!(std::fs::read_to_string(&other)?, "other");
    Ok(())
}

#[test]
fn an_existing_directory_receives_the_file() -> eyre::Result<()> {
    let drive = FakeDrive::start(serve_ranges)?;
    let directory = tempfile::tempdir()?;
    let downloads = directory.path().join("downloads");
    std::fs::create_dir(&downloads)?;

    drive
        .gdown(directory.path())
        .args(["FILE_ID", "-O", "downloads"])
        .assert()
        .success();
    assert_eq!(
        std::fs::read_to_string(downloads.join("data.bin"))?,
        CONTENT
    );
    Ok(())
}
