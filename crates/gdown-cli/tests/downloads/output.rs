//! Checks what `gdown` prints.

use color_eyre::eyre;

use crate::fake_drive::{FakeDrive, Reply};

#[test]
fn standard_output_carries_only_the_file() -> eyre::Result<()> {
    let drive = FakeDrive::start(|_| Reply::file("data.bin", "content"))?;
    let directory = tempfile::tempdir()?;

    let output = drive
        .gdown(directory.path())
        .args(["FILE_ID", "-O", "-"])
        .output()?;
    assert!(output.status.success());
    assert_eq!(output.stdout, b"content");
    assert!(String::from_utf8(output.stderr)?.contains("downloading to stdout"));
    Ok(())
}

#[test]
fn the_proxy_password_is_not_printed() -> eyre::Result<()> {
    let drive = FakeDrive::start(|_| Reply::file("data.bin", "content"))?;
    let directory = tempfile::tempdir()?;

    let output = drive.gdown(directory.path()).arg("FILE_ID").output()?;
    assert!(output.status.success());
    assert!(!String::from_utf8(output.stdout)?.contains("proxy-password"));
    assert!(!String::from_utf8(output.stderr)?.contains("proxy-password"));

    // The `#` makes this proxy URL invalid.
    let output = assert_cmd::cargo::cargo_bin_cmd!("gdown")
        .args(["FILE_ID", "--proxy=user:proxy-password#1@127.0.0.1:1"])
        .output()?;
    assert!(!output.status.success());
    assert!(!String::from_utf8(output.stdout)?.contains("proxy-password"));
    assert!(!String::from_utf8(output.stderr)?.contains("proxy-password"));
    Ok(())
}

#[test]
fn a_failed_request_names_its_reason() -> eyre::Result<()> {
    // Nothing listens on port 1.
    let output = assert_cmd::cargo::cargo_bin_cmd!("gdown")
        .args(["FILE_ID", "--proxy=http://127.0.0.1:1"])
        .output()?;
    assert!(!output.status.success());
    assert!(String::from_utf8(output.stderr)?.contains("tcp connect error"));
    Ok(())
}
