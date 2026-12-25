mod widget;

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};
use wox_plugin::{
    export_wox_plugin, Context, CopyParams, GetWidgetSnapshotsOption, GetWidgetSnapshotsResult,
    HttpFetchOption, InitParams, LogLevel, OpenUrlOption, PluginResult, Query, QueryResponse,
    QueryResult, ReadCacheOption, RunWidgetActionOption, RunWidgetActionResult, WoxApi, WoxImage,
    WoxPlugin, WriteCacheOption,
};

// The primary host can hit its Cloudflare quota (HTTP 429), so fall back to the official mirror.
const API_URLS: &[&str] = &["https://60s.viki.moe/v2/60s", "https://60s.b23.run/v2/60s"];
const CACHE_KEY: &str = "news_v1";
const CACHE_TTL_SECS: u64 = 10 * 60;

const OPEN_ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="var(--wox-theme-icon-color)" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><path d="M14 5h5v5M19 5l-9 9"/><path d="M13 7H6a2 2 0 0 0-2 2v9a2 2 0 0 0 2 2h9a2 2 0 0 0 2-2v-7"/></svg>"#;
const SEARCH_ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="var(--wox-theme-icon-color)" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><circle cx="11" cy="11" r="7"/><path d="m20 20-4-4"/></svg>"#;
const COPY_ICON_SVG: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="var(--wox-theme-icon-color)" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"><rect x="8" y="8" width="12" height="12" rx="2"/><path d="M16 8V6a2 2 0 0 0-2-2H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h2"/></svg>"#;

/// The subset of the 60s API payload that this plugin uses.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
struct NewsData {
    date: String,
    news: Vec<String>,
    tip: String,
    cover: String,
    link: String,
}

/// Cached payload together with its fetch time (unix seconds).
#[derive(Debug, Serialize, Deserialize)]
struct CacheEntry {
    ts: u64,
    data: NewsData,
}

fn plugin_icon() -> WoxImage {
    WoxImage::relative_path("images/app.svg")
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn translate_or(ctx: &Context, api: &WoxApi, key: &str, fallback: &str) -> String {
    let v = api.get_translation(ctx, key);
    if v.is_empty() || v == key {
        fallback.to_string()
    } else {
        v
    }
}

/// Percent-encodes a string for use in a URL query value.
fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn google_search_url(headline: &str) -> String {
    format!("https://www.google.com/search?q={}", url_encode(headline.trim()))
}

/// Parses the API response body, returning an error message on failure.
fn parse_response(body: &str) -> Result<NewsData, String> {
    let root: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("Unexpected error: {e}"))?;
    if !root.is_object() {
        return Err("Invalid JSON root".to_string());
    }
    let code = root.get("code").cloned().unwrap_or(serde_json::Value::Null);
    if code.as_i64() != Some(200) {
        let shown = if code.is_null() { "None".to_string() } else { code.to_string() };
        return Err(format!("API error: code={shown}"));
    }
    let data = root.get("data").cloned().unwrap_or_else(|| serde_json::json!({}));
    if !data.is_object() {
        return Err("Invalid data payload".to_string());
    }
    // Non-string news entries are skipped, like the original script.
    let news = data
        .get("news")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|n| n.as_str().map(|s| s.trim().to_string())).collect())
        .unwrap_or_default();
    let text = |k: &str| data.get(k).and_then(|v| v.as_str()).unwrap_or("").to_string();
    Ok(NewsData {
        date: text("date"),
        news,
        tip: text("tip"),
        cover: text("cover"),
        link: text("link"),
    })
}

/// Returns the news matching the keyword (case-insensitive); an empty keyword keeps all.
fn filter_news(news: &[String], keyword: &str) -> Vec<String> {
    let kw = keyword.trim().to_lowercase();
    news.iter()
        .filter(|n| kw.is_empty() || n.to_lowercase().contains(&kw))
        .cloned()
        .collect()
}

/// Loads cached news, returning `(data, is_fresh)`.
fn read_cached_entry(ctx: &Context, api: &WoxApi) -> Option<(NewsData, bool)> {
    let res = api.read_cache(ctx, ReadCacheOption::new(CACHE_KEY));
    if !res.success || !res.found {
        return None;
    }
    let entry: CacheEntry = serde_json::from_str(&res.data).ok()?;
    let fresh = now_secs().saturating_sub(entry.ts) < CACHE_TTL_SECS;
    Some((entry.data, fresh))
}

/// Describes a non-2xx status so a plain-text error body is never parsed as JSON.
fn http_status_error(status: i32) -> Option<String> {
    if (200..300).contains(&status) {
        None
    } else {
        Some(format!("HTTP {status}"))
    }
}

/// Fetches and parses one endpoint.
fn fetch_from(ctx: &Context, api: &WoxApi, url: &str) -> Result<NewsData, String> {
    let resp = api.http_fetch(
        ctx,
        HttpFetchOption::new(url)
            .header("User-Agent", "Mozilla/5.0 Wox.Plugin.60s")
            .timeout_ms(6_000),
    );
    if !resp.success {
        return Err(format!("Network error: {}", resp.err_msg));
    }
    if let Some(err) = http_status_error(resp.status_code) {
        return Err(err);
    }
    parse_response(&resp.body)
}

fn fetch_news(ctx: &Context, api: &WoxApi) -> Result<NewsData, String> {
    fetch_news_with_force(ctx, api, false)
}

fn fetch_news_with_force(
    ctx: &Context,
    api: &WoxApi,
    force_refresh: bool,
) -> Result<NewsData, String> {
    let cached = read_cached_entry(ctx, api);
    if !force_refresh {
        if let Some((data, true)) = cached {
            return Ok(data);
        }
    }
    let stale = cached.map(|(data, _)| data);
    let mut last_err = String::new();
    let mut fetched = None;
    for url in API_URLS {
        match fetch_from(ctx, api, url) {
            Ok(d) => {
                fetched = Some(d);
                break;
            }
            Err(e) => {
                api.log(ctx, LogLevel::Warning, format!("fetch {url} failed: {e}"));
                last_err = e;
            }
        }
    }
    let Some(data) = fetched else {
        if let Some(data) = stale {
            return Ok(data);
        }
        return Err(last_err);
    };
    if let Ok(json) = serde_json::to_string(&CacheEntry { ts: now_secs(), data: data.clone() }) {
        let w = api.write_cache(ctx, WriteCacheOption::new(CACHE_KEY, json));
        if !w.success {
            api.log(ctx, LogLevel::Warning, format!("write cache failed: {}", w.err_msg));
        }
    }
    Ok(data)
}

fn build_news_result(ctx: &Context, api: &WoxApi, headline: &str) -> QueryResult {
    let url = google_search_url(headline);
    let text = headline.to_string();
    let open = api
        .action(ctx, "i18n:action_search_news", move |c, a, _| {
            let res = a.open_url(c, OpenUrlOption::new(&url));
            if !res.success {
                a.log(c, LogLevel::Error, format!("open url failed: {}", res.err_msg));
            }
        })
        .with_icon(WoxImage::svg(SEARCH_ICON_SVG))
        .with_default(true);
    let copy = api
        .action(ctx, "i18n:action_copy", move |c, a, _| {
            a.copy(c, CopyParams::text(&text));
        })
        .with_icon(WoxImage::svg(COPY_ICON_SVG));
    QueryResult::new(headline)
        .with_icon(plugin_icon())
        .with_actions(vec![open, copy])
}

fn build_header(ctx: &Context, api: &WoxApi, data: &NewsData) -> Option<QueryResult> {
    if data.date.is_empty() && data.tip.is_empty() {
        return None;
    }
    let title = translate_or(ctx, api, "header_title", "60s news - %s").replace("%s", &data.date);
    let mut res = QueryResult::new(title).with_icon(plugin_icon());
    if !data.tip.is_empty() {
        res = res.with_subtitle(
            translate_or(ctx, api, "tip_prefix", "Tip: %s").replace("%s", &data.tip),
        );
    }
    if !data.link.is_empty() {
        let link = data.link.clone();
        let open = api
            .action(ctx, "i18n:action_open_cover", move |c, a, _| {
                a.open_url(c, OpenUrlOption::new(&link));
            })
            .with_icon(WoxImage::svg(OPEN_ICON_SVG))
            .with_default(true);
        res = res.with_actions(vec![open]);
    }
    Some(res)
}

#[derive(Default)]
pub struct SixtySecondsPlugin;

impl WoxPlugin for SixtySecondsPlugin {
    fn init(&mut self, _ctx: &Context, _api: &WoxApi, _params: InitParams) -> PluginResult<()> {
        Ok(())
    }

    fn query(&mut self, ctx: &Context, api: &WoxApi, query: Query) -> PluginResult<QueryResponse> {
        let data = match fetch_news(ctx, api) {
            Ok(d) => d,
            Err(err) => {
                return Ok(QueryResponse::from_results(vec![QueryResult::new(translate_or(
                    ctx,
                    api,
                    "fetch_failed_title",
                    "Failed to fetch 60s news",
                ))
                .with_subtitle(err)
                .with_icon(plugin_icon())]));
            }
        };

        let keyword = query.search.trim().to_string();
        let matched = filter_news(&data.news, &keyword);
        let mut results = Vec::new();
        if matched.is_empty() {
            let title = if keyword.is_empty() {
                translate_or(ctx, api, "no_news_title", "No news available")
            } else {
                translate_or(ctx, api, "no_results_title", "No news matches '%s'")
                    .replace("%s", &keyword)
            };
            results.push(QueryResult::new(title).with_icon(plugin_icon()));
            return Ok(QueryResponse::from_results(results));
        }
        // Keep the original order: header first, then headlines top-down.
        let total = matched.len() as i64;
        if keyword.is_empty() {
            if let Some(h) = build_header(ctx, api, &data) {
                results.push(h.with_score(total + 1));
            }
        }
        for (i, n) in matched.iter().enumerate() {
            results.push(build_news_result(ctx, api, n).with_score(total - i as i64));
        }
        Ok(QueryResponse::from_results(results))
    }

    fn get_widget_snapshots(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        option: GetWidgetSnapshotsOption,
    ) -> PluginResult<GetWidgetSnapshotsResult> {
        widget::snapshots(ctx, api, option)
    }

    fn run_widget_action(
        &mut self,
        ctx: &Context,
        api: &WoxApi,
        option: RunWidgetActionOption,
    ) -> PluginResult<RunWidgetActionResult> {
        widget::widget_action(ctx, api, option)
    }
}

export_wox_plugin!(SixtySecondsPlugin);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_url_query() {
        assert_eq!(url_encode("a b&中"), "a%20b%26%E4%B8%AD");
        assert_eq!(
            google_search_url("  hi there "),
            "https://www.google.com/search?q=hi%20there"
        );
    }

    #[test]
    fn parses_valid_response() {
        let body = r#"{"code":200,"data":{"date":"2026-12-09","news":[" a ",1,"b"],"tip":"t","link":"https://x"}}"#;
        let d = parse_response(body).unwrap();
        assert_eq!(d.date, "2026-12-09");
        assert_eq!(d.news, vec!["a", "b"]);
        assert_eq!(d.tip, "t");
        assert_eq!(d.link, "https://x");
    }

    #[test]
    fn rejects_bad_responses() {
        assert_eq!(parse_response("[]").unwrap_err(), "Invalid JSON root");
        assert_eq!(parse_response(r#"{"code":500}"#).unwrap_err(), "API error: code=500");
        assert_eq!(parse_response("{}").unwrap_err(), "API error: code=None");
        assert_eq!(
            parse_response(r#"{"code":200,"data":3}"#).unwrap_err(),
            "Invalid data payload"
        );
        assert!(parse_response("nope").is_err());
    }

    #[test]
    fn filters_news_case_insensitively() {
        let news = vec!["Apple news".to_string(), "天气预报".to_string(), "other".to_string()];
        assert_eq!(filter_news(&news, "").len(), 3);
        assert_eq!(filter_news(&news, " APPLE "), vec!["Apple news"]);
        assert_eq!(filter_news(&news, "天气"), vec!["天气预报"]);
        assert!(filter_news(&news, "zzz").is_empty());
    }

    #[test]
    fn flags_non_2xx_status() {
        assert_eq!(http_status_error(200), None);
        assert_eq!(http_status_error(429).as_deref(), Some("HTTP 429"));
        assert_eq!(http_status_error(0).as_deref(), Some("HTTP 0"));
    }

    #[test]
    fn cache_entry_roundtrip() {
        let e = CacheEntry { ts: 5, data: NewsData { date: "d".into(), ..Default::default() } };
        let s = serde_json::to_string(&e).unwrap();
        let back: CacheEntry = serde_json::from_str(&s).unwrap();
        assert_eq!(back.ts, 5);
        assert_eq!(back.data.date, "d");
    }
}
