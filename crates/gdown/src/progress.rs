//! Reports terminal download progress through `indicatif`.

use indicatif::{ProgressBar, ProgressStyle};

use crate::types::Progress;

/// A [`Progress`] implementation backed by [`indicatif::ProgressBar`].
///
/// Requires the `indicatif` crate feature.
///
/// The progress bar starts as a spinner and switches to a determinate bar
/// once the total size is known (passed via [`Progress::on_progress`]).
/// After [`Progress::on_finish`] it starts anew for the next file.
pub struct IndicatifProgress {
    bar: ProgressBar,
}

impl IndicatifProgress {
    /// Creates a spinner that becomes a byte progress bar once a total is reported.
    #[must_use]
    pub fn new() -> Self {
        let bar = ProgressBar::new_spinner();
        bar.set_style(
            ProgressStyle::default_bar()
                .template("{spinner:.green} [{elapsed_precise}] [{wide_bar:.cyan/blue}] {bytes}/{total_bytes} ({bytes_per_sec})")
                .unwrap_or_else(|_| ProgressStyle::default_bar())
                .progress_chars("#>-"),
        );
        Self { bar }
    }
}

impl Default for IndicatifProgress {
    fn default() -> Self {
        Self::new()
    }
}

impl Progress for IndicatifProgress {
    fn on_progress(&self, downloaded: u64, total: Option<u64>) {
        if self.bar.is_finished() {
            self.bar.reset();
        }
        match total {
            Some(total) => self.bar.set_length(total),
            None => self.bar.unset_length(),
        }
        self.bar.set_position(downloaded);
    }

    fn on_finish(&self) {
        self.bar.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::IndicatifProgress;
    use crate::types::Progress as _;

    #[test]
    fn the_bar_starts_anew_for_each_file() {
        let progress = IndicatifProgress::new();
        progress.on_progress(1000, Some(1000));
        progress.on_finish();

        progress.on_progress(10, Some(3000));
        assert!(!progress.bar.is_finished());
        assert_eq!(progress.bar.position(), 10);
        assert_eq!(progress.bar.length(), Some(3000));
    }
}
