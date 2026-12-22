pub(crate) use super::data::CallbackOp;

pub(crate) fn channel(chat_id: &str, ch_page: usize, chlist_page: usize) -> String {
    format!(
        "{}|{chat_id}|{ch_page}|{chlist_page}",
        op_prefix(CallbackOp::Channel)
    )
}

pub(crate) fn channel_list(page: usize) -> String {
    format!("{}|{page}", op_prefix(CallbackOp::ChannelList))
}

pub(crate) fn language(code: &str, chlist_page: usize) -> String {
    format!("{}|{code}|{chlist_page}", op_prefix(CallbackOp::Language))
}

pub(crate) fn unsub(sub_id: i64, page: usize, ch_page: usize, chlist_page: usize) -> String {
    format!(
        "{}|{sub_id}|{page}|{ch_page}|{chlist_page}",
        op_prefix(CallbackOp::Unsub)
    )
}

pub(crate) fn unsub_page(chat_id: &str, page: usize, ch_page: usize, chlist_page: usize) -> String {
    format!(
        "{}|{chat_id}|{page}|{ch_page}|{chlist_page}",
        op_prefix(CallbackOp::UnsubPage)
    )
}

pub(crate) fn unsub_all_ask(
    chat_id: &str,
    page: usize,
    ch_page: usize,
    chlist_page: usize,
) -> String {
    format!(
        "{}|{chat_id}|{page}|{ch_page}|{chlist_page}",
        op_prefix(CallbackOp::UnsubAllAsk)
    )
}

pub(crate) fn unsub_all(chat_id: &str, page: usize, ch_page: usize, chlist_page: usize) -> String {
    format!(
        "{}|{chat_id}|{page}|{ch_page}|{chlist_page}",
        op_prefix(CallbackOp::UnsubAll)
    )
}

pub(crate) fn resume_all(chat_id: &str, chlist_page: usize, ch_page: usize) -> String {
    format!(
        "{}|{chat_id}|{chlist_page}|{ch_page}",
        op_prefix(CallbackOp::ResumeAll)
    )
}

pub(crate) fn config(chat_id: &str, ch_page: usize, chlist_page: usize) -> String {
    format!(
        "{}|{chat_id}|{ch_page}|{chlist_page}",
        op_prefix(CallbackOp::Config)
    )
}

pub(crate) fn config_page(
    op: CallbackOp,
    chat_id: &str,
    ch_page: usize,
    chlist_page: usize,
) -> String {
    debug_assert!(matches!(
        op,
        CallbackOp::ConfigInterval
            | CallbackOp::ConfigMode
            | CallbackOp::ConfigSource
            | CallbackOp::ConfigLinkPreview
            | CallbackOp::ConfigCaption
    ));
    format!("{}|{chat_id}|{ch_page}|{chlist_page}", op_prefix(op))
}

pub(crate) fn config_value(
    op: CallbackOp,
    chat_id: &str,
    value: &str,
    ch_page: usize,
    chlist_page: usize,
) -> String {
    debug_assert!(matches!(
        op,
        CallbackOp::ConfigIntervalValue
            | CallbackOp::ConfigModeValue
            | CallbackOp::ConfigSourceValue
    ));
    format!(
        "{}|{chat_id}|{value}|{ch_page}|{chlist_page}",
        op_prefix(op)
    )
}

pub(crate) fn source(sub_id: i64, ch_page: usize, chlist_page: usize) -> String {
    format!(
        "{}|{sub_id}|{ch_page}|{chlist_page}",
        op_prefix(CallbackOp::Source)
    )
}

pub(crate) fn source_action(
    op: CallbackOp,
    sub_id: i64,
    ch_page: usize,
    chlist_page: usize,
) -> String {
    debug_assert!(matches!(
        op,
        CallbackOp::SourcePause
            | CallbackOp::SourceResume
            | CallbackOp::SourceRename
            | CallbackOp::SourceIntervalPage
            | CallbackOp::SourceModePage
            | CallbackOp::SourceSourcePage
            | CallbackOp::SourceCaption
            | CallbackOp::SourceLinkPreview
            | CallbackOp::SourceFilter
            | CallbackOp::SourceFilterToggle
            | CallbackOp::SourceFilterMode
            | CallbackOp::SourceFilterKeywords
    ));
    format!("{}|{sub_id}|{ch_page}|{chlist_page}", op_prefix(op))
}

pub(crate) fn source_value(
    op: CallbackOp,
    sub_id: i64,
    value: &str,
    ch_page: usize,
    chlist_page: usize,
) -> String {
    debug_assert!(matches!(
        op,
        CallbackOp::SourceIntervalValue
            | CallbackOp::SourceModeValue
            | CallbackOp::SourceSourceValue
    ));
    format!("{}|{sub_id}|{value}|{ch_page}|{chlist_page}", op_prefix(op))
}

pub(crate) fn cookies(platform: &str) -> String {
    format!("{}|{platform}", op_prefix(CallbackOp::Cookies))
}

pub(crate) fn value_callback(
    op: CallbackOp,
    id_seg: &str,
    value: &str,
    ch_page: usize,
    chlist_page: usize,
) -> String {
    match op {
        CallbackOp::ConfigIntervalValue
        | CallbackOp::ConfigModeValue
        | CallbackOp::ConfigSourceValue => config_value(op, id_seg, value, ch_page, chlist_page),
        CallbackOp::SourceIntervalValue
        | CallbackOp::SourceModeValue
        | CallbackOp::SourceSourceValue => source_value(
            op,
            id_seg.parse().unwrap_or_default(),
            value,
            ch_page,
            chlist_page,
        ),
        _ => unreachable!("value_callback op: {op:?}"),
    }
}

pub(crate) fn cancelop() -> String {
    op_prefix(CallbackOp::CancelOp)
}

pub(crate) fn page() -> String {
    op_prefix(CallbackOp::Page)
}

pub(crate) fn op_prefix(op: CallbackOp) -> String {
    format!("c|{}", op.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::callback_protocol::data::CallbackData;

    #[test]
    fn constructors_round_trip_through_the_parser() {
        let cases = [
            (CallbackOp::Channel, channel("-1001", 2, 3)),
            (CallbackOp::ChannelList, channel_list(4)),
            (CallbackOp::Language, language("zh", 4)),
            (CallbackOp::Unsub, unsub(7, 1, 2, 3)),
            (CallbackOp::UnsubPage, unsub_page("-1001", 1, 2, 3)),
            (CallbackOp::UnsubAllAsk, unsub_all_ask("-1001", 1, 2, 3)),
            (CallbackOp::UnsubAll, unsub_all("-1001", 1, 2, 3)),
            (CallbackOp::ResumeAll, resume_all("-1001", 3, 2)),
            (CallbackOp::Config, config("-1001", 2, 3)),
            (
                CallbackOp::ConfigInterval,
                config_page(CallbackOp::ConfigInterval, "-1001", 2, 3),
            ),
            (
                CallbackOp::ConfigModeValue,
                config_value(CallbackOp::ConfigModeValue, "-1001", "title_summary", 2, 3),
            ),
            (CallbackOp::Source, source(7, 2, 3)),
            (
                CallbackOp::SourcePause,
                source_action(CallbackOp::SourcePause, 7, 2, 3),
            ),
            (
                CallbackOp::SourceIntervalValue,
                source_value(CallbackOp::SourceIntervalValue, 7, "inherit", 2, 3),
            ),
            (CallbackOp::Cookies, cookies("weibo")),
            (CallbackOp::CancelOp, "c|cancelop".to_string()),
            (CallbackOp::Page, "c|page".to_string()),
        ];
        for (op, raw) in cases {
            let parsed = CallbackData::parse(&raw).expect(&raw);
            assert_eq!(parsed.op, op, "{raw}");
            let a = parsed.args;
            match op {
                CallbackOp::Channel => {
                    assert_eq!(a.id, Some("-1001"), "{raw}");
                    assert_eq!((a.ch_page, a.chlist_page), (2, 3), "{raw}");
                }
                CallbackOp::ChannelList => assert_eq!(a.page, 4, "{raw}"),
                CallbackOp::Language => {
                    assert_eq!(a.value, Some("zh"), "{raw}");
                    assert_eq!(a.chlist_page, 4, "{raw}");
                }
                CallbackOp::Unsub => {
                    assert_eq!(a.id, Some("7"), "{raw}");
                    assert_eq!((a.page, a.ch_page, a.chlist_page), (1, 2, 3), "{raw}");
                }
                CallbackOp::UnsubPage | CallbackOp::UnsubAllAsk | CallbackOp::UnsubAll => {
                    assert_eq!(a.id, Some("-1001"), "{raw}");
                    assert_eq!((a.page, a.ch_page, a.chlist_page), (1, 2, 3), "{raw}");
                }
                CallbackOp::ResumeAll => {
                    assert_eq!(a.id, Some("-1001"), "{raw}");
                    assert_eq!((a.chlist_page, a.ch_page), (3, 2), "{raw}");
                }
                CallbackOp::Config | CallbackOp::ConfigInterval => {
                    assert_eq!(a.id, Some("-1001"), "{raw}");
                    assert_eq!((a.ch_page, a.chlist_page), (2, 3), "{raw}");
                }
                CallbackOp::ConfigModeValue => {
                    assert_eq!(a.id, Some("-1001"), "{raw}");
                    assert_eq!(a.value, Some("title_summary"), "{raw}");
                    assert_eq!((a.ch_page, a.chlist_page), (2, 3), "{raw}");
                }
                CallbackOp::Source | CallbackOp::SourcePause => {
                    assert_eq!(a.id, Some("7"), "{raw}");
                    assert_eq!((a.ch_page, a.chlist_page), (2, 3), "{raw}");
                }
                CallbackOp::SourceIntervalValue => {
                    assert_eq!(a.id, Some("7"), "{raw}");
                    assert_eq!(a.value, Some("inherit"), "{raw}");
                    assert_eq!((a.ch_page, a.chlist_page), (2, 3), "{raw}");
                }
                CallbackOp::Cookies => assert_eq!(a.value, Some("weibo"), "{raw}"),
                CallbackOp::CancelOp | CallbackOp::Page => {}
                _ => panic!("unexpected round-trip op {op:?}"),
            }
        }
    }

    #[test]
    fn longest_pages_stay_within_telegram_callback_limit() {
        let chat_id = "-1001234567890123";
        let max = usize::from(u16::MAX);
        for raw in [
            channel(chat_id, max, max),
            language("zh", max),
            unsub_page(chat_id, max, max, max),
            unsub_all_ask(chat_id, max, max, max),
            unsub_all(chat_id, max, max, max),
            resume_all(chat_id, max, max),
            config(chat_id, max, max),
            config_page(CallbackOp::ConfigInterval, chat_id, max, max),
            source(1, max, max),
            source_action(CallbackOp::SourcePause, 1, max, max),
        ] {
            assert!(
                raw.len() <= 64,
                "callback data too long ({}): {raw}",
                raw.len()
            );
            let parsed = CallbackData::parse(&raw).expect("parses");
            let preserved = parsed.args.page == max
                || parsed.args.ch_page == max
                || parsed.args.chlist_page == max;
            assert!(preserved, "page args were truncated: {raw}");
        }
    }

    #[test]
    fn language_payloads_round_trip_and_accept_legacy_shapes() {
        let picker = language("", 5);
        let parsed = CallbackData::parse(&picker).expect(&picker);
        assert_eq!(parsed.args.value, None);
        assert_eq!(parsed.args.chlist_page, 5);
        for (raw, expected) in [("c|lang", None), ("c|lang|zh", Some("zh"))] {
            let parsed = CallbackData::parse(raw).expect(raw);
            assert_eq!(parsed.args.value, expected);
            assert_eq!(parsed.args.chlist_page, 0);
        }
    }

    #[test]
    fn op_prefix_matches_the_constructor_op() {
        assert_eq!(op_prefix(CallbackOp::ConfigIntervalValue), "c|cfgiv");
        assert_eq!(op_prefix(CallbackOp::SourceIntervalValue), "c|srcfi");
    }
}
