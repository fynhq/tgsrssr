use std::collections::{HashMap, HashSet};

pub(super) const MEDIA_DL_MAX_RETRIES: i64 = 10;
pub(super) const MEDIA_DL_MAX_DEFER_ROUNDS: i64 = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FlowAction {
    Continue,
    DeferContinue,
    DeferBreak,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MediaRetryStep {
    Proceed,
    Retry { fail_count: i64, notify: bool },
    Abandon { fail_count: i64 },
    Degrade { fail_count: i64 },
}

pub(super) fn media_retry_step(
    media_only: bool,
    download_failed: bool,
    stored: i64,
    notify_warnings: bool,
) -> MediaRetryStep {
    if !download_failed {
        return MediaRetryStep::Proceed;
    }
    let fail_count = stored.saturating_add(1);
    if media_only {
        if fail_count >= MEDIA_DL_MAX_RETRIES {
            MediaRetryStep::Abandon { fail_count }
        } else {
            MediaRetryStep::Retry {
                fail_count,
                notify: notify_warnings,
            }
        }
    } else if fail_count < MEDIA_DL_MAX_DEFER_ROUNDS {
        MediaRetryStep::Retry {
            fail_count,
            notify: false,
        }
    } else {
        MediaRetryStep::Degrade { fail_count }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PlatformRound {
    AllFailed,
    AllOk,
    Mixed,
}

// Connection-level failures that suggest the proxy path itself is down (HTTP status errors excluded).
pub(super) fn is_proxy_transport_failure(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<reqwest::Error>()
            .is_some_and(|re| re.is_connect() || re.is_timeout())
    })
}

#[derive(Debug, Default)]
struct PlatformAccum {
    samples: HashMap<i64, bool>,
}

// Per-source samples accumulated across fetch cycles until every active source contributed once.
#[derive(Debug, Default)]
pub(super) struct PlatformHealth {
    accums: HashMap<&'static str, PlatformAccum>,
}

impl PlatformHealth {
    pub(super) fn record(
        &mut self,
        platform: &'static str,
        active_ids: &HashSet<i64>,
        sub_id: i64,
        ok: bool,
    ) {
        if active_ids.is_empty() || !active_ids.contains(&sub_id) {
            return;
        }
        let accum = self.accums.entry(platform).or_default();
        accum.samples.retain(|id, _| active_ids.contains(id));
        accum.samples.insert(sub_id, ok);
    }

    pub(super) fn take_verdict(
        &mut self,
        platform: &'static str,
        active_ids: &HashSet<i64>,
    ) -> Option<PlatformRound> {
        if active_ids.is_empty() {
            self.accums.remove(platform);
            return None;
        }
        let accum = self.accums.get_mut(platform)?;
        accum.samples.retain(|id, _| active_ids.contains(id));
        if !active_ids.iter().all(|id| accum.samples.contains_key(id)) {
            return None;
        }
        let ok_count = accum.samples.values().filter(|ok| **ok).count();
        let verdict = if ok_count == active_ids.len() {
            PlatformRound::AllOk
        } else if ok_count == 0 {
            PlatformRound::AllFailed
        } else {
            PlatformRound::Mixed
        };
        accum.samples.clear();
        Some(verdict)
    }
}

pub(super) fn effective_feed_title(
    title_overridden: bool,
    fetched: Option<&str>,
    stored: Option<&str>,
) -> String {
    if title_overridden {
        return stored.unwrap_or_default().to_string();
    }
    fetched
        .filter(|s| !s.trim().is_empty())
        .or(stored)
        .unwrap_or_default()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn media_only_counts_up_to_the_cap_then_abandons() {
        assert_eq!(
            media_retry_step(true, true, 0, true),
            MediaRetryStep::Retry {
                fail_count: 1,
                notify: true
            }
        );
        assert_eq!(
            media_retry_step(true, true, 8, true),
            MediaRetryStep::Retry {
                fail_count: 9,
                notify: true
            }
        );
        assert_eq!(
            media_retry_step(true, true, 9, false),
            MediaRetryStep::Abandon { fail_count: 10 }
        );
        assert_eq!(
            media_retry_step(true, true, i64::MAX, true),
            MediaRetryStep::Abandon {
                fail_count: i64::MAX
            }
        );
    }

    #[test]
    fn normal_mode_defers_then_degrades_on_the_third_failure() {
        assert_eq!(
            media_retry_step(false, true, 0, false),
            MediaRetryStep::Retry {
                fail_count: 1,
                notify: false
            }
        );
        assert_eq!(
            media_retry_step(false, true, 1, true),
            MediaRetryStep::Retry {
                fail_count: 2,
                notify: false
            }
        );
        assert_eq!(
            media_retry_step(false, true, 2, true),
            MediaRetryStep::Degrade { fail_count: 3 }
        );
    }

    #[test]
    fn no_download_failure_proceeds_without_counting() {
        assert_eq!(
            media_retry_step(false, false, 0, false),
            MediaRetryStep::Proceed
        );
        assert_eq!(
            media_retry_step(false, false, 5, true),
            MediaRetryStep::Proceed
        );
        assert_eq!(
            media_retry_step(true, false, 0, true),
            MediaRetryStep::Proceed
        );
        assert_eq!(
            media_retry_step(true, false, 9, true),
            MediaRetryStep::Proceed
        );
    }

    fn ids(list: &[i64]) -> HashSet<i64> {
        list.iter().copied().collect()
    }

    #[test]
    fn proxy_transport_failure_ignores_non_connection_errors() {
        assert!(!is_proxy_transport_failure(&anyhow::anyhow!(
            "HTTP 500 for https://example.com/feed"
        )));
        assert!(!is_proxy_transport_failure(&anyhow::anyhow!(
            "X GraphQL error: rate limited"
        )));
        assert!(!is_proxy_transport_failure(&anyhow::Error::new(
            vaegram::Error::Timeout
        )));
    }

    #[test]
    fn platform_health_waits_for_every_active_source() {
        let mut health = PlatformHealth::default();
        let active = ids(&[1, 2]);
        health.record("x", &active, 1, true);
        assert_eq!(health.take_verdict("x", &active), None);
        health.record("x", &active, 2, false);
        assert_eq!(
            health.take_verdict("x", &active),
            Some(PlatformRound::Mixed)
        );
        assert_eq!(health.take_verdict("x", &active), None);
    }

    #[test]
    fn platform_health_accumulates_staggered_rounds() {
        let mut health = PlatformHealth::default();
        let active = ids(&[1, 2]);
        health.record("weibo", &active, 1, false);
        assert_eq!(health.take_verdict("weibo", &active), None);
        health.record("weibo", &active, 2, false);
        assert_eq!(
            health.take_verdict("weibo", &active),
            Some(PlatformRound::AllFailed)
        );

        health.record("weibo", &active, 1, true);
        health.record("weibo", &active, 2, true);
        assert_eq!(
            health.take_verdict("weibo", &active),
            Some(PlatformRound::AllOk)
        );
    }

    #[test]
    fn platform_health_handles_active_set_changes() {
        let mut health = PlatformHealth::default();
        health.record("t", &ids(&[1]), 1, true);
        let grown = ids(&[1, 2]);
        assert_eq!(health.take_verdict("t", &grown), None);
        health.record("t", &grown, 2, true);
        assert_eq!(health.take_verdict("t", &grown), Some(PlatformRound::AllOk));

        health.record("t", &grown, 1, false);
        let shrunk = ids(&[1]);
        assert_eq!(
            health.take_verdict("t", &shrunk),
            Some(PlatformRound::AllFailed)
        );
    }

    #[test]
    fn platform_health_ignores_unknown_sources_and_empty_sets() {
        let mut health = PlatformHealth::default();
        let active = ids(&[1]);
        health.record("t", &active, 99, true);
        assert_eq!(health.take_verdict("t", &active), None);
        assert_eq!(health.take_verdict("t", &ids(&[])), None);
        health.record("t", &ids(&[]), 1, true);
        assert_eq!(health.take_verdict("t", &ids(&[])), None);
    }

    #[test]
    fn effective_title_prefers_fetched_value_unless_overridden() {
        assert_eq!(effective_feed_title(false, Some("new"), Some("old")), "new");
        assert_eq!(effective_feed_title(true, Some("new"), Some("old")), "old");
        assert_eq!(effective_feed_title(false, None, Some("old")), "old");
        assert_eq!(effective_feed_title(false, Some("  "), Some("old")), "old");
        assert_eq!(effective_feed_title(false, None, None), "");
    }
}
