use crate::{fetch_news_with_force, google_search_url, read_cached_entry, translate_or, NewsData};
use wox_plugin::{
    Context, CopyParams, GetWidgetSnapshotsOption, GetWidgetSnapshotsResult, OpenUrlOption,
    PluginResult, RunWidgetActionOption, RunWidgetActionResult, WidgetAction, WidgetEmptyState,
    WidgetItem, WidgetReason, WidgetSnapshot, WoxApi,
};

pub const DAILY_NEWS_WIDGET_ID: &str = "daily-news";
const MAX_ITEMS: usize = 12;

fn normalize_click_action(raw: Option<&str>) -> &str {
    match raw.map(str::trim) {
        Some("copy") => "copy",
        _ => "search",
    }
}

fn parse_item_index(action_id: &str) -> Option<usize> {
    action_id
        .strip_prefix("item/")?
        .trim()
        .parse::<usize>()
        .ok()
}

fn build_news_card(
    instance_id: String,
    data: &NewsData,
    click_action: &str,
    header_template: &str,
    action_template: &str,
) -> WidgetSnapshot {
    let mut items = Vec::new();
    let mut actions = Vec::new();
    let toolbar_title = if click_action == "copy" {
        "i18n:action_copy"
    } else {
        "i18n:action_search_news"
    };
    let alias_prefix = if click_action == "copy" {
        "Copy"
    } else {
        "Search"
    };

    for (idx, headline) in data.news.iter().take(MAX_ITEMS).enumerate() {
        let trimmed = headline.trim();
        if trimmed.is_empty() {
            continue;
        }
        let action_id = format!("item/{idx}");
        items.push(WidgetItem {
            id: format!("news-{idx}"),
            title: trimmed.to_string(),
            action_id: Some(action_id.clone()),
            ..Default::default()
        });
        actions.push(WidgetAction {
            id: action_id,
            title: action_template.replace("{title}", trimmed),
            toolbar_title: Some(toolbar_title.into()),
            search_aliases: Some(vec![format!("{alias_prefix} {trimmed}")]),
        });
    }

    let mut card_action_ids = Vec::new();
    let cover_target = if !data.link.is_empty() {
        data.link.as_str()
    } else {
        data.cover.as_str()
    };
    if cover_target.starts_with("https://") || cover_target.starts_with("http://") {
        actions.push(WidgetAction {
            id: "open-cover".into(),
            title: "i18n:action_open_cover".into(),
            toolbar_title: Some("i18n:action_open_cover".into()),
            search_aliases: Some(vec!["Open 60s news image".into()]),
        });
        card_action_ids.push("open-cover".into());
    }

    let title = if data.date.trim().is_empty() {
        None
    } else {
        Some(header_template.replace("%s", data.date.trim()))
    };

    WidgetSnapshot {
        instance_id,
        title,
        items: Some(items),
        actions: Some(actions),
        card_action_ids: Some(card_action_ids),
        empty_state: Some(WidgetEmptyState {
            title: "i18n:no_news_title".into(),
            subtitle: Some("i18n:widget_empty_subtitle".into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

pub(crate) fn snapshots(
    ctx: &Context,
    api: &WoxApi,
    option: GetWidgetSnapshotsOption,
) -> PluginResult<GetWidgetSnapshotsResult> {
    let manual = option.refresh_reason() == Some(WidgetReason::Manual);
    let requests: Vec<_> = option
        .instances
        .into_iter()
        .filter(|req| req.widget_id == DAILY_NEWS_WIDGET_ID)
        .collect();
    if requests.is_empty() {
        return Ok(GetWidgetSnapshotsResult::default());
    }

    let data = match fetch_news_with_force(ctx, api, manual) {
        Ok(d) => d,
        Err(err) => {
            return Ok(GetWidgetSnapshotsResult {
                snapshots: requests
                    .into_iter()
                    .map(|req| WidgetSnapshot {
                        instance_id: req.instance_id,
                        error: Some(err.clone()),
                        ..Default::default()
                    })
                    .collect(),
            });
        }
    };

    let header_template = translate_or(ctx, api, "header_title", "60s news - %s");
    let search_template = translate_or(ctx, api, "widget_search_headline", "Search: {title}");
    let copy_template = translate_or(ctx, api, "widget_copy_headline", "Copy: {title}");

    let snapshots = requests
        .into_iter()
        .map(|req| {
            let click_action =
                normalize_click_action(req.settings.get("click_action").map(String::as_str));
            let action_template = if click_action == "copy" {
                copy_template.as_str()
            } else {
                search_template.as_str()
            };
            build_news_card(
                req.instance_id,
                &data,
                click_action,
                &header_template,
                action_template,
            )
        })
        .collect();

    Ok(GetWidgetSnapshotsResult { snapshots })
}

pub(crate) fn widget_action(
    ctx: &Context,
    api: &WoxApi,
    option: RunWidgetActionOption,
) -> PluginResult<RunWidgetActionResult> {
    if option.widget_id != DAILY_NEWS_WIDGET_ID {
        return Ok(RunWidgetActionResult { success: false });
    }

    let data = match read_cached_entry(ctx, api) {
        Some((cached, _)) => cached,
        None => match fetch_news_with_force(ctx, api, false) {
            Ok(fetched) => fetched,
            Err(_) => return Ok(RunWidgetActionResult { success: false }),
        },
    };

    if option.action_id == "open-cover" {
        let target = if !data.link.is_empty() {
            data.link.as_str()
        } else {
            data.cover.as_str()
        };
        if !(target.starts_with("https://") || target.starts_with("http://")) {
            return Ok(RunWidgetActionResult { success: false });
        }
        let res = api.open_url(ctx, OpenUrlOption::new(target));
        return Ok(RunWidgetActionResult {
            success: res.success,
        });
    }

    let Some(idx) = parse_item_index(&option.action_id) else {
        return Ok(RunWidgetActionResult { success: false });
    };
    let Some(headline) = data
        .news
        .get(idx)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    else {
        return Ok(RunWidgetActionResult { success: false });
    };

    let click_action =
        normalize_click_action(option.settings.get("click_action").map(String::as_str));
    if click_action == "copy" {
        api.copy(ctx, CopyParams::text(headline));
        return Ok(RunWidgetActionResult { success: true });
    }

    let res = api.open_url(ctx, OpenUrlOption::new(google_search_url(headline)));
    Ok(RunWidgetActionResult {
        success: res.success,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_news_card_and_caps_to_twelve() {
        let data = NewsData {
            date: "2026-12-12".into(),
            news: (1..=15).map(|i| format!("Headline {i}")).collect(),
            tip: "Keep learning".into(),
            cover: String::new(),
            link: "https://example.com/60s".into(),
        };

        let card = build_news_card(
            "n1".into(),
            &data,
            "search",
            "60s news - %s",
            "Search: {title}",
        );
        assert_eq!(card.title.as_deref(), Some("60s news - 2026-12-12"));
        let items = card.items.unwrap();
        let actions = card.actions.unwrap();
        assert_eq!(items.len(), MAX_ITEMS);
        assert_eq!(card.card_action_ids, Some(vec!["open-cover".into()]));
        for item in &items {
            assert!(actions
                .iter()
                .any(|a| Some(&a.id) == item.action_id.as_ref()));
        }
    }

    #[test]
    fn switches_toolbar_for_copy_mode_and_parses_indexes() {
        let data = NewsData {
            date: String::new(),
            news: vec!["First item".into()],
            ..Default::default()
        };
        let card = build_news_card("n2".into(), &data, "copy", "60s news - %s", "Copy: {title}");
        assert_eq!(card.title, None);
        assert_eq!(card.card_action_ids, Some(vec![]));
        let actions = card.actions.unwrap();
        assert_eq!(
            actions[0].toolbar_title.as_deref(),
            Some("i18n:action_copy")
        );
        assert_eq!(parse_item_index("item/0"), Some(0));
        assert_eq!(parse_item_index("item/abc"), None);
    }
}
