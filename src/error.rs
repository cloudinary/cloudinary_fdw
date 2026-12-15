// HTTP status and rate-limit handling, and credential redaction. Pure: no
// host imports.
//
// ref: https://cloudinary.com/documentation/admin_api#error_handling
// ref: https://cloudinary.com/documentation/admin_api#usage_limits

use serde_json::Value as JsonValue;

// longest snippet of a non-JSON error body included in a message
const MAX_BODY_SNIPPET: usize = 200;

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.trim())
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct RateLimit {
    pub limit: u64,
    pub remaining: u64,
    pub reset: Option<String>,
}

impl RateLimit {
    // read `X-FeatureRateLimit-*` headers, returned on Admin and Search calls
    pub(crate) fn from_headers(headers: &[(String, String)]) -> Option<Self> {
        Some(Self {
            limit: header(headers, "x-featureratelimit-limit")?.parse().ok()?,
            remaining: header(headers, "x-featureratelimit-remaining")?
                .parse()
                .ok()?,
            reset: header(headers, "x-featureratelimit-reset").map(str::to_owned),
        })
    }

    // fewer than 10% of the hourly allowance left
    pub(crate) fn is_low(&self) -> bool {
        self.limit > 0 && self.remaining.saturating_mul(10) < self.limit
    }

    pub(crate) fn notice(&self) -> String {
        format!(
            "cloudinary_fdw: Admin API rate limit is low: {} of {} requests left, resets at {}",
            self.remaining,
            self.limit,
            self.reset.as_deref().unwrap_or("unknown")
        )
    }
}

// Cloudinary's `{"error": {"message": "..."}}`, else a short body snippet
fn api_message(body: &str) -> String {
    serde_json::from_str::<JsonValue>(body)
        .ok()
        .and_then(|v| {
            v.pointer("/error/message")
                .and_then(|m| m.as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| {
            let snippet: String = body.chars().take(MAX_BODY_SNIPPET).collect();
            if snippet.trim().is_empty() {
                "no error message".to_owned()
            } else {
                snippet
            }
        })
}

// error message for a non-2xx response
pub(crate) fn status_error(status: u16, headers: &[(String, String)], body: &str) -> String {
    match status {
        401 | 403 => {
            format!("Cloudinary authentication failed (HTTP {status}): check api_key and secret")
        }
        420 | 429 => {
            let reset = header(headers, "x-featureratelimit-reset").unwrap_or("unknown");
            format!("Cloudinary rate limit exceeded (HTTP {status}); the limit resets at {reset}")
        }
        _ => format!(
            "Cloudinary API error (HTTP {status}): {}",
            api_message(body)
        ),
    }
}

// replace every occurrence of each secret with `***`
pub(crate) fn redact(msg: &str, secrets: &[String]) -> String {
    secrets
        .iter()
        .filter(|s| !s.is_empty())
        .fold(msg.to_owned(), |acc, s| acc.replace(s.as_str(), "***"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn rate_limit_headers() {
        let h = headers(&[
            ("X-FeatureRateLimit-Limit", "500"),
            ("x-featureratelimit-remaining", "49"),
            ("X-FeatureRateLimit-Reset", "Wed, 03 Oct 2012 08:00:00 GMT"),
        ]);
        let rl = RateLimit::from_headers(&h).unwrap();
        assert_eq!(rl.limit, 500);
        assert_eq!(rl.remaining, 49);
        assert!(rl.is_low());
        assert!(rl.notice().contains("49 of 500"));
        assert!(rl.notice().contains("08:00:00 GMT"));

        let ok = RateLimit {
            remaining: 50,
            ..rl.clone()
        };
        assert!(!ok.is_low());
        assert_eq!(RateLimit::from_headers(&headers(&[])), None);
        assert_eq!(
            RateLimit::from_headers(&headers(&[
                ("x-featureratelimit-limit", "x"),
                ("x-featureratelimit-remaining", "1")
            ])),
            None
        );
    }

    #[test]
    fn auth_errors() {
        for status in [401, 403] {
            assert_eq!(
                status_error(
                    status,
                    &[],
                    r#"{"error":{"message":"Invalid api_key abc"}}"#
                ),
                format!(
                    "Cloudinary authentication failed (HTTP {status}): check api_key and secret"
                )
            );
        }
    }

    #[test]
    fn rate_limit_errors_include_reset() {
        let h = headers(&[("X-FeatureRateLimit-Reset", "Wed, 03 Oct 2012 08:00:00 GMT")]);
        let msg = status_error(420, &h, "");
        assert_eq!(
            msg,
            "Cloudinary rate limit exceeded (HTTP 420); the limit resets at Wed, 03 Oct 2012 08:00:00 GMT"
        );
        assert!(status_error(429, &[], "").contains("resets at unknown"));
    }

    #[test]
    fn other_errors_include_api_message() {
        assert_eq!(
            status_error(400, &[], r#"{"error":{"message":"Invalid expression"}}"#),
            "Cloudinary API error (HTTP 400): Invalid expression"
        );
        assert_eq!(
            status_error(500, &[], "<html>oops</html>"),
            "Cloudinary API error (HTTP 500): <html>oops</html>"
        );
        assert_eq!(
            status_error(502, &[], ""),
            "Cloudinary API error (HTTP 502): no error message"
        );
        let long = "x".repeat(1000);
        let prefix = "Cloudinary API error (HTTP 500): ";
        assert_eq!(
            status_error(500, &[], &long),
            format!("{prefix}{}", "x".repeat(MAX_BODY_SNIPPET))
        );
    }

    #[test]
    fn redaction() {
        let secrets = vec!["s3cr3t".to_string(), "dG9rZW4=".to_string(), String::new()];
        assert_eq!(
            redact("auth s3cr3t and dG9rZW4= failed", &secrets),
            "auth *** and *** failed"
        );
        assert_eq!(redact("nothing here", &secrets), "nothing here");
    }
}
