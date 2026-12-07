//! A call's warnings: what `run.warn` collected, bounded so a task that warns per row cannot grow
//! its run's history row.

use super::run::storable_text;

/// The most warnings one run keeps; later ones are counted in a last "and N more" line.
pub(crate) const MAX_WARNINGS: usize = 20;
/// The most bytes of one warning kept; a longer one is cut on a character boundary.
pub(crate) const MAX_WARNING_BYTES: usize = 1000;

#[derive(Debug, Default)]
pub(crate) struct Warnings {
    kept: Vec<String>,
    more: usize,
}

impl Warnings {
    pub(crate) fn push(&mut self, text: String) {
        if self.kept.len() == MAX_WARNINGS {
            self.more += 1;
            return;
        }
        self.kept.push(storable_text(text, MAX_WARNING_BYTES));
    }

    /// The kept warnings, then a line counting the rest when there were more; empties the
    /// collector.
    pub(crate) fn take(&mut self) -> Vec<String> {
        let mut list = std::mem::take(&mut self.kept);
        let more = std::mem::take(&mut self.more);
        match more {
            0 => {}
            1 => list.push("and 1 more warning".to_owned()),
            more => list.push(format!("and {more} more warnings")),
        }
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_first_warnings_and_counts_the_rest() {
        let mut warnings = Warnings::default();
        for number in 0..MAX_WARNINGS + 3 {
            warnings.push(format!("row {number} skipped"));
        }
        let list = warnings.take();
        assert_eq!(list.len(), MAX_WARNINGS + 1);
        assert_eq!(list[0], "row 0 skipped");
        assert_eq!(list[MAX_WARNINGS - 1], format!("row {} skipped", MAX_WARNINGS - 1));
        assert_eq!(list[MAX_WARNINGS], "and 3 more warnings");
        assert!(warnings.take().is_empty(), "taking empties the collector");
    }

    #[test]
    fn one_extra_warning_is_counted_in_the_singular() {
        let mut warnings = Warnings::default();
        for _ in 0..=MAX_WARNINGS {
            warnings.push("again".to_owned());
        }
        assert_eq!(warnings.take().last().map(String::as_str), Some("and 1 more warning"));
    }

    #[test]
    fn a_nul_character_is_replaced() {
        let mut warnings = Warnings::default();
        warnings.push("a\0b".to_owned());
        assert_eq!(warnings.take(), ["a\u{fffd}b"]);
    }

    #[test]
    fn a_long_warning_is_cut_on_a_character_boundary() {
        let mut warnings = Warnings::default();
        warnings.push("é".repeat(MAX_WARNING_BYTES));
        let list = warnings.take();
        assert!(list[0].len() <= MAX_WARNING_BYTES);
        assert!(list[0].ends_with(" [cut]"));
    }
}
