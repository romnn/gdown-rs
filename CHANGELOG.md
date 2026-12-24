# Changelog

## Unreleased

- **A download no longer replaces an existing file unless `-O` names it.** gdown stops before the
  transfer when the name came from the server, also for the files of a folder. Pass `--continue` to
  keep the files that are there, or remove them to download them again.
- **On Windows, characters that are not allowed in file names become `_`.**

## v0.1.1

- **Prebuilt binaries and a Homebrew cask for the `gdown` CLI.**
- **Folder downloads keep remote names from escaping the output directory.**
- **A download that does not resume truncates a stale `.part` file.**
- **The library forwards Reqwest's TLS backend features.**
