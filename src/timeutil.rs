//! Time conversions at the feed-rs model boundary.

use feed_rs::model::Entry;
use jiff::Timestamp;

pub(crate) fn entry_timestamp(entry: &Entry) -> Option<Timestamp> {
    entry
        .published
        .as_ref()
        .or(entry.updated.as_ref())
        .map(|z| z.timestamp())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry_with(published: Option<Timestamp>) -> Entry {
        crate::platforms::make_entry(
            "id".to_string(),
            "t".to_string(),
            "a".to_string(),
            "b".to_string(),
            "text/html",
            "u".to_string(),
            published,
        )
    }

    #[test]
    fn entry_timestamp_prefers_published() {
        let ts = Timestamp::new(1_700_000_000, 0).unwrap();
        let mut e = entry_with(Some(ts));
        e.updated = None;
        assert_eq!(entry_timestamp(&e), Some(ts));
    }

    #[test]
    fn entry_timestamp_none_when_both_missing() {
        assert_eq!(entry_timestamp(&entry_with(None)), None);
    }
}
