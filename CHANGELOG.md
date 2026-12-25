# Changelog

## Unreleased

- **A download no longer replaces an existing file unless `-O` names it.** gdown stops before the
  transfer when the name came from the server, also for the files of a folder. Pass `--continue` to
  keep the files that are there, or remove them to download them again.
- **Partial downloads are named `<output>.gdown.part`.** gdown no longer writes to a `.part` file of
  another program. It does not continue a `.part` file of an earlier version either: rename that file
  to continue it.
- **On Windows, characters that are not allowed in file names become `_`.**
- **An HTTP error response is an error.** Its body is no longer saved as the file or appended to a
  partial one.
- **Every Google Drive link downloads what it points to.** Share links, `/preview` links and the
  address a browser downloads from work like an ID, and a folder link needs no `--folder`. `--fuzzy`
  and `DownloadOptions::fuzzy` are gone: remove them from your calls.
- **A web page from Google Drive is never saved as the file.** A link without an ID, a refused file or
  a second confirmation page is an error.
- **Shared HTML files and `--format html` download.**
- **Google Docs, Sheets and Slides export again** now that Google answers their ID with 404.
- **`--continue` resumes exactly `<output>.gdown.part`.** That also works for a plain file name, and the
  partial file of another output is never touched.
- **`-O` accepts an existing directory without a trailing slash.** On Windows, `/` ends a directory
  path too.
- **Logs go to stderr.** With `-O -`, stdout carries nothing but the file.
- **Error messages include the reason, such as a refused connection.**
- **gdown no longer prints the `--proxy` URL, which can include a password.**
- **In folder downloads, the progress bar starts anew for each file.**

## v0.1.1

- **Prebuilt binaries and a Homebrew cask for the `gdown` CLI.**
- **Folder downloads keep remote names from escaping the output directory.**
- **A download that does not resume truncates a stale `.part` file.**
- **The library forwards Reqwest's TLS backend features.**
