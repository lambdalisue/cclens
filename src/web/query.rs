//! URL query percent-decoding and typed parameter parsing matching CLI semantics.

use std::collections::BTreeMap;

use crate::adapter::harness::Harness;
use crate::cli::views::sessions::{SessionSort, parse_sort};
use crate::core::bucket::{Bucket, JST_OFFSET_SECS};
use crate::core::period::{self, TimeRange, WindowPair};
use crate::core::scope::ScopeFilter;

use super::auth::hex_nibble;
use super::http::WebError;

fn decode_percent(input: &str, plus_as_space: bool) -> Result<String, WebError> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' if plus_as_space => {
                out.push(b' ');
                i += 1;
            }
            b'%' => {
                let (Some(&h), Some(&l)) = (bytes.get(i + 1), bytes.get(i + 2)) else {
                    return Err(WebError::BadRequest {
                        code: "invalid_query",
                        message: "malformed percent-encoding".to_string(),
                    });
                };
                let (Some(hi), Some(lo)) = (hex_nibble(h), hex_nibble(l)) else {
                    return Err(WebError::BadRequest {
                        code: "invalid_query",
                        message: "malformed percent-encoding".to_string(),
                    });
                };
                out.push((hi << 4) | lo);
                i += 3;
            }
            byte => {
                out.push(byte);
                i += 1;
            }
        }
    }
    String::from_utf8(out).map_err(|_| WebError::BadRequest {
        code: "invalid_query",
        message: "invalid UTF-8 in percent-encoded text".to_string(),
    })
}

/// Percent-decode a query component (`%XX` UTF-8 bytes and `+` -> `' '`),
/// rejecting malformed `%` escapes or invalid UTF-8 with `400 BadRequest`.
pub fn percent_decode(input: &str) -> Result<String, WebError> {
    decode_percent(input, true)
}

/// Percent-decode a URL path (`%XX` UTF-8 bytes, keeping `+` literal).
pub(crate) fn percent_decode_path(input: &str) -> Result<String, WebError> {
    decode_percent(input, false)
}

/// Parse a URL query string (with or without leading `?`) into percent-decoded
/// key/value pairs.
pub fn parse_query(query: &str) -> Result<BTreeMap<String, String>, WebError> {
    let trimmed = query.strip_prefix('?').unwrap_or(query);
    let mut params = BTreeMap::new();
    if trimmed.is_empty() {
        return Ok(params);
    }
    for pair in trimmed.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_val) = pair.split_once('=').unwrap_or((pair, ""));
        let key = percent_decode(raw_key)?;
        let val = percent_decode(raw_val)?;
        params.insert(key, val);
    }
    Ok(params)
}

/// Extract a non-empty parameter value, treating absent or `""` as `None`.
pub fn non_empty_param<'a>(params: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    params
        .get(key)
        .map(String::as_str)
        .filter(|s| !s.is_empty())
}

/// Parse `?scope=` using `ScopeFilter::parse`, defaulting empty/absent to `All`.
pub fn parse_scope_param(params: &BTreeMap<String, String>) -> Result<ScopeFilter, WebError> {
    match non_empty_param(params, "scope") {
        None => Ok(ScopeFilter::All),
        Some(value) => ScopeFilter::parse(value).ok_or_else(|| WebError::BadRequest {
            code: "invalid_scope",
            message: format!("unknown scope '{value}' (global | project | project:<slug>)"),
        }),
    }
}

/// Parse optional `?harness=` using `Harness::parse`.
pub fn parse_harness_param(params: &BTreeMap<String, String>) -> Result<Option<Harness>, WebError> {
    match non_empty_param(params, "harness") {
        None => Ok(None),
        Some(value) => Harness::parse(value)
            .map(Some)
            .ok_or_else(|| WebError::BadRequest {
                code: "invalid_harness",
                message: format!("unknown harness '{value}' ({})", Harness::label_list()),
            }),
    }
}

/// Parse `?last=` / `?since=` / `?until=` using `core::period::resolve` at an
/// explicit `now_epoch_secs` clock value.
pub fn parse_window_params_at(
    params: &BTreeMap<String, String>,
    now_epoch_secs: i64,
) -> Result<TimeRange, WebError> {
    let since = non_empty_param(params, "since");
    let until = non_empty_param(params, "until");
    let last = non_empty_param(params, "last");
    period::resolve(since, until, last, now_epoch_secs, JST_OFFSET_SECS).map_err(|message| {
        WebError::BadRequest {
            code: "invalid_window",
            message,
        }
    })
}

/// Parse `?last=` / `?since=` / `?until=` using the current wall clock.
pub fn parse_window_params(params: &BTreeMap<String, String>) -> Result<TimeRange, WebError> {
    parse_window_params_at(params, crate::time::now_epoch_secs())
}

/// Parse `?last=` / `?since=` / `?until=` into a `trend` comparison pair at an
/// explicit `now_epoch` clock value (`core::period::resolve_pair`).
pub fn parse_pair_window(
    params: &BTreeMap<String, String>,
    now_epoch: i64,
) -> Result<WindowPair, WebError> {
    let since = non_empty_param(params, "since");
    let until = non_empty_param(params, "until");
    let last = non_empty_param(params, "last");
    period::resolve_pair(since, until, last, now_epoch, JST_OFFSET_SECS).map_err(|message| {
        WebError::BadRequest {
            code: "invalid_window",
            message,
        }
    })
}

/// Parse optional `?by=` granularity (`year|month|week|day|hour`).
pub fn parse_bucket(params: &BTreeMap<String, String>) -> Result<Option<Bucket>, WebError> {
    match non_empty_param(params, "by") {
        None => Ok(None),
        Some(value) => Bucket::parse(value)
            .map(Some)
            .ok_or_else(|| WebError::BadRequest {
                code: "invalid_bucket",
                message: format!("unknown --by value '{value}' (year|month|week|day|hour)"),
            }),
    }
}

/// Parse optional `?sort=` for sessions (`tokens|duration|friction`, default `tokens`).
pub(crate) fn parse_session_sort(
    params: &BTreeMap<String, String>,
) -> Result<SessionSort, WebError> {
    parse_sort(non_empty_param(params, "sort")).map_err(|err| WebError::BadRequest {
        code: "invalid_sort",
        message: err.to_string(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percent_decode_handles_encoded_colons_spaces_utf8_and_rejects_malformed() {
        assert_eq!(
            percent_decode("project%3Amy-app").unwrap(),
            "project:my-app"
        );
        assert_eq!(
            percent_decode("hello+world%20%2B").unwrap(),
            "hello world +"
        );
        assert_eq!(
            percent_decode("%E6%97%A5%E6%9C%AC%E8%AA%9E").unwrap(),
            "日本語"
        );
        assert_eq!(
            percent_decode_path("/assets/%2e%2e/a+b").unwrap(),
            "/assets/../a+b"
        );

        for bad in ["%ZZ", "%", "%2", "abc%2g", "%FF%FE"] {
            let err = percent_decode(bad).unwrap_err();
            assert_eq!(err.status_code(), 400, "expected 400 for {bad:?}");
        }
    }

    #[test]
    fn parse_query_decodes_keys_values_and_empty_fields() {
        let params = parse_query("harness=claude&scope=project%3Amy-app&last=&since=").unwrap();
        assert_eq!(params.get("harness").map(String::as_str), Some("claude"));
        assert_eq!(
            params.get("scope").map(String::as_str),
            Some("project:my-app")
        );
        assert_eq!(non_empty_param(&params, "last"), None);
        assert_eq!(non_empty_param(&params, "since"), None);
        assert!(parse_query("").unwrap().is_empty());
        assert_eq!(parse_query("bad=%ZZ").unwrap_err().status_code(), 400);
    }

    #[test]
    fn parse_scope_and_harness_match_cli_vocabularies() {
        assert_eq!(
            parse_scope_param(&BTreeMap::new()).unwrap(),
            ScopeFilter::All
        );
        assert_eq!(
            parse_scope_param(&parse_query("scope=").unwrap()).unwrap(),
            ScopeFilter::All
        );
        assert_eq!(
            parse_scope_param(&parse_query("scope=global").unwrap()).unwrap(),
            ScopeFilter::Global
        );
        assert_eq!(
            parse_scope_param(&parse_query("scope=project").unwrap()).unwrap(),
            ScopeFilter::Project(None)
        );
        assert_eq!(
            parse_scope_param(&parse_query("scope=project%3Amy-app").unwrap()).unwrap(),
            ScopeFilter::Project(Some("my-app".to_string()))
        );
        for bad in ["scope=project:", "scope=all", "scope=bogus"] {
            let params = parse_query(bad).unwrap();
            assert_eq!(parse_scope_param(&params).unwrap_err().status_code(), 400);
        }

        assert_eq!(parse_harness_param(&BTreeMap::new()).unwrap(), None);
        assert_eq!(
            parse_harness_param(&parse_query("harness=").unwrap()).unwrap(),
            None
        );
        assert_eq!(
            parse_harness_param(&parse_query("harness=opencode").unwrap()).unwrap(),
            Some(Harness::Opencode)
        );
        assert_eq!(
            parse_harness_param(&parse_query("harness=unknown").unwrap())
                .unwrap_err()
                .status_code(),
            400
        );
    }

    #[test]
    fn parse_window_params_enforces_period_rules_and_mutual_exclusion() {
        assert_eq!(
            parse_window_params_at(&BTreeMap::new(), 1_700_000_000).unwrap(),
            TimeRange::ALL
        );
        let rolling =
            parse_window_params_at(&parse_query("last=7d").unwrap(), 1_700_000_000).unwrap();
        assert_eq!(rolling.end, Some(1_700_000_000));
        assert_eq!(rolling.start, Some(1_700_000_000 - 7 * 86_400));

        let dated = parse_window_params_at(
            &parse_query("since=2026-10-01&until=2026-10-07").unwrap(),
            1_700_000_000,
        )
        .unwrap();
        assert_eq!(dated.start, Some(1_790_780_400));
        assert_eq!(dated.end, Some(1_791_385_199));

        for bad in [
            "last=7d&since=2026-10-01",
            "last=7d&until=2026-10-07",
            "since=2026-10-07&until=2026-10-01",
            "since=2026/10/01",
            "last=7",
        ] {
            let params = parse_query(bad).unwrap();
            assert_eq!(
                parse_window_params_at(&params, 1_700_000_000)
                    .unwrap_err()
                    .status_code(),
                400,
                "expected 400 for {bad}"
            );
        }
    }

    #[test]
    fn parse_pair_window_mirrors_cli_trend_pair_rules() {
        let now = 1_700_000_000_i64;
        // Default (no params) -> 7d rolling pair
        let default_pair = parse_pair_window(&BTreeMap::new(), now).unwrap();
        assert_eq!(
            default_pair,
            period::resolve_pair(None, None, None, now, JST_OFFSET_SECS).unwrap()
        );

        // Explicit --since + --until
        let dated = parse_pair_window(
            &parse_query("since=2026-10-01&until=2026-10-07").unwrap(),
            1_800_000_000,
        )
        .unwrap();
        assert_eq!(
            dated,
            period::resolve_pair(
                Some("2026-10-01"),
                Some("2026-10-07"),
                None,
                1_800_000_000,
                JST_OFFSET_SECS
            )
            .unwrap()
        );

        // until without since, last combined with dates, invalid span/date -> 400
        for bad in [
            "until=2026-10-07",
            "last=7d&since=2026-10-01",
            "last=7d&until=2026-10-07",
            "since=2026/10/01",
            "last=bad",
        ] {
            let params = parse_query(bad).unwrap();
            assert_eq!(
                parse_pair_window(&params, 1_800_000_000)
                    .unwrap_err()
                    .status_code(),
                400,
                "expected 400 for {bad}"
            );
        }
    }

    #[test]
    fn parse_bucket_and_session_sort_match_cli_vocabularies() {
        use crate::cli::views::sessions::SessionSort;
        use crate::core::bucket::Bucket;

        assert_eq!(parse_bucket(&BTreeMap::new()).unwrap(), None);
        assert_eq!(parse_bucket(&parse_query("by=").unwrap()).unwrap(), None);
        assert_eq!(
            parse_bucket(&parse_query("by=day").unwrap()).unwrap(),
            Some(Bucket::Day)
        );
        assert_eq!(
            parse_bucket(&parse_query("by=week").unwrap()).unwrap(),
            Some(Bucket::Week)
        );
        assert_eq!(
            parse_bucket(&parse_query("by=fortnight").unwrap())
                .unwrap_err()
                .status_code(),
            400
        );

        assert_eq!(
            parse_session_sort(&BTreeMap::new()).unwrap(),
            SessionSort::Tokens
        );
        assert_eq!(
            parse_session_sort(&parse_query("sort=").unwrap()).unwrap(),
            SessionSort::Tokens
        );
        assert_eq!(
            parse_session_sort(&parse_query("sort=duration").unwrap()).unwrap(),
            SessionSort::Duration
        );
        assert_eq!(
            parse_session_sort(&parse_query("sort=friction").unwrap()).unwrap(),
            SessionSort::Friction
        );
        assert_eq!(
            parse_session_sort(&parse_query("sort=cost").unwrap())
                .unwrap_err()
                .status_code(),
            400
        );
    }
}
