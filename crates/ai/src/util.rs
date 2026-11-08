use lifehub_core::Error;
use serde_json::Value;

pub(crate) fn provider_err(provider: &str, message: impl std::fmt::Display) -> Error {
    Error::connector(provider, message.to_string())
}

/// Maps a reqwest error to `Unavailable` (connect/timeout) or a provider error.
pub(crate) fn http_err(provider: &str, e: reqwest::Error) -> Error {
    if e.is_connect() || e.is_timeout() {
        Error::Unavailable(format!("{provider}: {e}"))
    } else {
        provider_err(provider, e)
    }
}

/// Parses a model's JSON answer, tolerating a Markdown code fence around it.
pub(crate) fn parse_json_answer(provider: &str, text: &str) -> Result<Value, Error> {
    let t = text.trim();
    let t = t
        .strip_prefix("```json")
        .or_else(|| t.strip_prefix("```"))
        .map(|rest| rest.trim_end().trim_end_matches("```").trim())
        .unwrap_or(t);
    serde_json::from_str(t).map_err(|e| {
        let preview: String = t.chars().take(200).collect();
        provider_err(provider, format!("answer is not JSON ({e}): {preview}"))
    })
}

pub(crate) fn trim_url(url: &str) -> String {
    url.trim_end_matches('/').to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fenced_json() {
        let v = parse_json_answer("t", "```json\n{\"a\": 1}\n```").unwrap();
        assert_eq!(v["a"], 1);
        assert!(parse_json_answer("t", "nope").is_err());
    }
}
