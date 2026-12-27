#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParsedUpdate {
    Updated { latest: Option<String> },
    UpdateAvailable { latest: Option<String> },
    UpToDate,
    Failed(String),
}

pub fn parse_update_output(raw: &str, exit_ok: bool) -> ParsedUpdate {
    let trimmed = raw.trim();
    let obj = serde_json::from_str::<serde_json::Value>(trimmed)
        .ok()
        .and_then(|v| v.as_object().cloned());
    let get_str = |key: &str| {
        obj.as_ref()
            .and_then(|map| map.get(key))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
    };
    let status = get_str("status");
    let latest = get_str("latest");

    match status.as_deref() {
        Some("updated") => ParsedUpdate::Updated { latest },
        Some("update_available") => ParsedUpdate::UpdateAvailable { latest },
        Some("up_to_date" | "throttled" | "skipped") => ParsedUpdate::UpToDate,
        Some(other) => ParsedUpdate::Failed(format!("unexpected updater status: {other}")),
        None if exit_ok => ParsedUpdate::UpToDate,
        None => ParsedUpdate::Failed(
            get_str("error").unwrap_or_else(|| "invalid updater json output".to_owned()),
        ),
    }
}

pub fn extract_json_string(raw: &str, key: &str) -> Option<String> {
    let value: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
    value.as_object()?.get(key)?.as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_known_statuses() {
        assert_eq!(
            parse_update_output(r#"{"status":"updated","latest":"1.2.0"}"#, true),
            ParsedUpdate::Updated {
                latest: Some("1.2.0".to_owned()),
            }
        );
        assert_eq!(
            parse_update_output(r#"{"status":"update_available","latest":"1.3.0"}"#, true),
            ParsedUpdate::UpdateAvailable {
                latest: Some("1.3.0".to_owned()),
            }
        );
        for status in ["up_to_date", "throttled", "skipped"] {
            assert_eq!(
                parse_update_output(&format!(r#"{{"status":"{status}"}}"#), true),
                ParsedUpdate::UpToDate
            );
        }
        assert_eq!(
            parse_update_output(r#"{"status":"mystery"}"#, true),
            ParsedUpdate::Failed("unexpected updater status: mystery".to_owned())
        );
    }

    #[test]
    fn handles_missing_status_and_escaped_errors() {
        assert_eq!(parse_update_output("", true), ParsedUpdate::UpToDate);
        assert_eq!(
            parse_update_output("", false),
            ParsedUpdate::Failed("invalid updater json output".to_owned())
        );
        assert_eq!(
            parse_update_output(
                r#"{"error":"failed: \"C:\\mods\\path\"\nline2\/end"}"#,
                false
            ),
            ParsedUpdate::Failed("failed: \"C:\\mods\\path\"\nline2/end".to_owned())
        );
        assert_eq!(
            parse_update_output(r#"{"status":null,"latest":"2.0.0"}"#, false),
            ParsedUpdate::Failed("invalid updater json output".to_owned())
        );
    }

    #[test]
    fn ignores_nested_or_escaped_status_and_decodes_unicode_escapes() {
        assert_eq!(
            parse_update_output(
                r#"{"nested":{"status":"updated","latest":"9.9.9"},"error":"boom"}"#,
                false
            ),
            ParsedUpdate::Failed("boom".to_owned())
        );
        assert_eq!(
            parse_update_output(
                r#"{"error":"saw \"status\":\"updated\" in \u4e2d\u6587 log"}"#,
                false
            ),
            ParsedUpdate::Failed("saw \"status\":\"updated\" in 中文 log".to_owned())
        );
        assert_eq!(
            extract_json_string(r#"{"nested":{"status":"updated"}}"#, "status"),
            None
        );
    }
}
