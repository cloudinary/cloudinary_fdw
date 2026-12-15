// Cloudinary HTTP client over the Wrappers host `http` interface.
//
// Authenticates with HTTP Basic auth, records request statistics, watches
// rate-limit headers and turns non-2xx responses into errors. Every error
// leaving this module is scrubbed of the API secret and auth token.

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value as JsonValue, json};

use crate::bindings::supabase::wrappers::{
    http,
    stats::{self, Metric},
    types::FdwError,
    utils,
};
use crate::error::{RateLimit, redact, status_error};

pub(crate) const FDW_NAME: &str = "CloudinaryFdw";

#[derive(Debug, Default)]
pub(crate) struct Client {
    // `{api_url}/{cloud_name}`
    base_url: String,
    headers: Vec<(String, String)>,
    secrets: Vec<String>,
    rate_notice_sent: bool,
}

impl Client {
    pub(crate) fn new(api_url: &str, cloud_name: &str, api_key: &str, api_secret: &str) -> Self {
        let token = STANDARD.encode(format!("{api_key}:{api_secret}"));
        Self {
            base_url: format!("{}/{cloud_name}", api_url.trim_end_matches('/')),
            headers: vec![
                (
                    "user-agent".to_owned(),
                    "Wrappers Cloudinary FDW".to_owned(),
                ),
                ("authorization".to_owned(), format!("Basic {token}")),
            ],
            secrets: vec![api_secret.to_owned(), token],
            rate_notice_sent: false,
        }
    }

    // GET `{base}/{path}`; with `allow_404`, a 404 returns `Ok(None)`
    pub(crate) fn get(
        &mut self,
        path: &str,
        allow_404: bool,
    ) -> Result<Option<JsonValue>, FdwError> {
        self.send(http::Method::Get, path, String::new(), None, allow_404)
    }

    pub(crate) fn post_json(&mut self, path: &str, body: String) -> Result<JsonValue, FdwError> {
        self.send(
            http::Method::Post,
            path,
            body,
            Some("application/json"),
            false,
        )
        .map(Option::unwrap_or_default)
    }

    pub(crate) fn put_form(&mut self, path: &str, body: String) -> Result<JsonValue, FdwError> {
        self.send(
            http::Method::Put,
            path,
            body,
            Some("application/x-www-form-urlencoded"),
            false,
        )
        .map(Option::unwrap_or_default)
    }

    fn send(
        &mut self,
        method: http::Method,
        path: &str,
        body: String,
        content_type: Option<&str>,
        allow_404: bool,
    ) -> Result<Option<JsonValue>, FdwError> {
        let mut headers = self.headers.clone();
        if let Some(ct) = content_type {
            headers.push(("content-type".to_owned(), ct.to_owned()));
        }
        let req = http::Request {
            method,
            url: format!("{}/{}", self.base_url, path.trim_start_matches('/')),
            headers,
            body,
        };

        stats::inc_stats(FDW_NAME, Metric::BytesOut, req.body.len() as i64);
        inc_request_count();
        let resp = match req.method {
            http::Method::Get => http::get(&req),
            http::Method::Post => http::post(&req),
            http::Method::Put => http::put(&req),
            http::Method::Patch => http::patch(&req),
            http::Method::Delete => http::delete(&req),
        }
        .map_err(|e| self.redact(&format!("Cloudinary request failed: {e}")))?;
        stats::inc_stats(FDW_NAME, Metric::BytesIn, resp.body.len() as i64);

        if let Some(rl) = RateLimit::from_headers(&resp.headers)
            && rl.is_low()
            && !self.rate_notice_sent
        {
            utils::report_notice(&rl.notice());
            self.rate_notice_sent = true;
        }

        if resp.status_code == 404 && allow_404 {
            return Ok(None);
        }
        if !(200..300).contains(&resp.status_code) {
            return Err(self.redact(&status_error(resp.status_code, &resp.headers, &resp.body)));
        }

        serde_json::from_str(&resp.body)
            .map(Some)
            .map_err(|e| format!("cannot parse Cloudinary response as JSON: {e}"))
    }

    fn redact(&self, msg: &str) -> String {
        redact(msg, &self.secrets)
    }
}

// keep a running request count in the FDW's stats metadata, since the host
// `stats` metrics have no request counter
fn inc_request_count() {
    let mut meta = stats::get_metadata(FDW_NAME)
        .and_then(|m| serde_json::from_str::<JsonValue>(&m).ok())
        .filter(JsonValue::is_object)
        .unwrap_or_else(|| json!({}));
    let count = meta
        .get("requests")
        .and_then(JsonValue::as_i64)
        .unwrap_or(0);
    meta["requests"] = json!(count + 1);
    stats::set_metadata(FDW_NAME, &Some(meta.to_string()));
}
