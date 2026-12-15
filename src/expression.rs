// Translate Postgres quals, sorts and limits into a Cloudinary Search API
// request. Pure: no host imports, so it is unit-tested on the native target.
//
// Postgres re-checks every qual after the scan, so a pushed expression may
// match a SUPERSET of the SQL predicate but must never drop a matching row.
// Wherever Cloudinary's semantics are looser or coarser (case-insensitive
// format, whole-second dates, LIKE prefixes) we widen, never narrow.
//
// ref: https://cloudinary.com/documentation/search_method

use chrono::{DateTime, SecondsFormat};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

// largest page the Search API returns
pub(crate) const MAX_RESULTS: u32 = 500;

// string fields matched exactly with `field="value"`
const EQ_FIELDS: &[&str] = &[
    "public_id",
    "asset_id",
    "asset_folder",
    "resource_type",
    "type",
    "format",
    "moderation_status",
    "status",
];

// numeric fields that support range comparisons
const NUM_FIELDS: &[&str] = &["bytes", "width", "height"];

// date fields that support range comparisons
const DATE_FIELDS: &[&str] = &["created_at"];

// fields Cloudinary can sort search results by
const SORT_FIELDS: &[&str] = &["created_at", "public_id", "bytes"];

// a qual's constant value, decoupled from the host `Cell` type
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Scalar {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    // seconds since Unix epoch
    Date(i64),
    // microseconds since Unix epoch
    Timestamp(i64),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum QualValue {
    One(Scalar),
    List(Vec<Scalar>),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct QualSpec {
    pub field: String,
    pub operator: String,
    pub value: QualValue,
    pub use_or: bool,
}

impl QualSpec {
    #[cfg(test)]
    pub(crate) fn new(field: &str, operator: &str, value: Scalar) -> Self {
        Self {
            field: field.to_owned(),
            operator: operator.to_owned(),
            value: QualValue::One(value),
            use_or: false,
        }
    }

    #[cfg(test)]
    pub(crate) fn any(field: &str, values: Vec<Scalar>) -> Self {
        Self {
            field: field.to_owned(),
            operator: "=".to_owned(),
            value: QualValue::List(values),
            use_or: true,
        }
    }
}

// quote a string value, escaping backslashes and double quotes
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('"');
    out
}

fn iso8601(micros: i64) -> Option<String> {
    DateTime::from_timestamp_micros(micros).map(|t| t.to_rfc3339_opts(SecondsFormat::Secs, true))
}

// timestamps as microseconds, truncated to the enclosing whole second
// (floor) and the next one (ceil) so the pushed range is a superset
fn date_bounds(value: &Scalar) -> Option<(i64, i64)> {
    let micros = match value {
        Scalar::Timestamp(t) => *t,
        Scalar::Date(d) => d.checked_mul(1_000_000)?,
        _ => return None,
    };
    let floor = micros.div_euclid(1_000_000) * 1_000_000;
    let ceil = if floor == micros {
        floor
    } else {
        floor + 1_000_000
    };
    Some((floor, ceil))
}

fn range_expr(field: &str, op: &str, value: &Scalar) -> Option<String> {
    if NUM_FIELDS.contains(&field) {
        // integers keep the exact operator; fractional values are widened to
        // the enclosing integers since these fields are whole numbers
        let (lo, hi) = match value {
            Scalar::Int(v) => {
                return match op {
                    "<" | "<=" | ">" | ">=" => Some(format!("{field}{op}{v}")),
                    "=" => Some(format!("{field}>={v} AND {field}<={v}")),
                    _ => None,
                };
            }
            Scalar::Float(v) if v.is_finite() => (v.floor() as i64, v.ceil() as i64),
            _ => return None,
        };
        return match op {
            ">" | ">=" => Some(format!("{field}>={lo}")),
            "<" | "<=" => Some(format!("{field}<={hi}")),
            "=" => Some(format!("{field}>={lo} AND {field}<={hi}")),
            _ => None,
        };
    }

    if DATE_FIELDS.contains(&field) {
        let (floor, ceil) = date_bounds(value)?;
        let (lo, hi) = (quote(&iso8601(floor)?), quote(&iso8601(ceil)?));
        return match op {
            ">" | ">=" => Some(format!("{field}>={lo}")),
            "<" | "<=" => Some(format!("{field}<={hi}")),
            "=" => Some(format!("{field}>={lo} AND {field}<={hi}")),
            _ => None,
        };
    }

    None
}

// the literal prefix of a LIKE pattern, up to the first character that is
// a LIKE wildcard ('%', '_'), an escape ('\'), or not safe to send unquoted
// in a Search API prefix query
fn like_prefix(pattern: &str) -> Option<&str> {
    let end = pattern
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '/' || c == '-' || c == '.'))
        .unwrap_or(pattern.len());
    let prefix = &pattern[..end];
    // a pattern without a wildcard is an equality, handled as `=` by
    // Postgres itself; a leading '-' would read as negation
    if prefix.is_empty() || end == pattern.len() || prefix.starts_with('-') {
        return None;
    }
    Some(prefix)
}

fn qual_expr(qual: &QualSpec) -> Option<String> {
    let field = qual.field.as_str();
    let op = qual.operator.as_str();

    match &qual.value {
        // `col in (...)` arrives as one qual with an array value and use_or
        QualValue::List(values) => {
            if !qual.use_or || op != "=" || !EQ_FIELDS.contains(&field) || values.is_empty() {
                return None;
            }
            let terms = values
                .iter()
                .map(|v| match v {
                    Scalar::Str(s) => Some(format!("{field}={}", quote(s))),
                    _ => None,
                })
                .collect::<Option<Vec<_>>>()?;
            Some(format!("({})", terms.join(" OR ")))
        }
        // any other OR'ed qual can't be ANDed into the expression
        QualValue::One(_) if qual.use_or => None,
        QualValue::One(value) => match (op, value) {
            ("=", Scalar::Str(s)) if EQ_FIELDS.contains(&field) => {
                Some(format!("{field}={}", quote(s)))
            }
            ("~~", Scalar::Str(pattern)) if field == "public_id" => {
                like_prefix(pattern).map(|p| format!("{field}:{p}*"))
            }
            ("?", Scalar::Str(tag)) if field == "tags" => Some(format!("tags={}", quote(tag))),
            _ => range_expr(field, op, value),
        },
    }
}

// build the Search API expression from quals; `None` when nothing can be
// pushed down. The second value lists the fields that were pushed.
pub(crate) fn build_expression(quals: &[QualSpec]) -> (Option<String>, Vec<String>) {
    let mut terms = Vec::new();
    let mut fields = Vec::new();
    for qual in quals {
        if let Some(term) = qual_expr(qual) {
            terms.push(term);
            fields.push(qual.field.clone());
        }
    }
    let expr = if terms.is_empty() {
        None
    } else {
        Some(terms.join(" AND "))
    };
    (expr, fields)
}

// translate `order by` into `sort_by`, pushing the leading run of sortable
// fields. Postgres always re-sorts, so a partial push is still correct.
pub(crate) fn build_sort_by(sorts: &[(String, bool)]) -> Vec<(String, &'static str)> {
    sorts
        .iter()
        .take_while(|(field, _)| SORT_FIELDS.contains(&field.as_str()))
        .map(|(field, reversed)| (field.clone(), if *reversed { "desc" } else { "asc" }))
        .collect()
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct SearchRequest {
    pub expression: Option<String>,
    pub sort_by: Vec<(String, &'static str)>,
    pub with_field: Vec<String>,
}

impl SearchRequest {
    pub(crate) fn body(&self, max_results: u32, next_cursor: Option<&str>) -> String {
        let mut body = JsonMap::new();
        if let Some(expr) = &self.expression {
            body.insert("expression".into(), json!(expr));
        }
        if !self.sort_by.is_empty() {
            let sort_by: Vec<JsonValue> = self
                .sort_by
                .iter()
                .map(|(field, dir)| json!({ field: dir }))
                .collect();
            body.insert("sort_by".into(), JsonValue::Array(sort_by));
        }
        body.insert("max_results".into(), json!(max_results));
        if !self.with_field.is_empty() {
            body.insert("with_field".into(), json!(self.with_field));
        }
        if let Some(cursor) = next_cursor {
            body.insert("next_cursor".into(), json!(cursor));
        }
        JsonValue::Object(body).to_string()
    }
}

// columns fetched only when asked for via `with_field`
pub(crate) fn with_fields<'a>(columns: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for col in columns {
        if ["tags", "context", "metadata"].contains(&col) && !out.iter().any(|c| c == col) {
            out.push(col.to_owned());
        }
    }
    out
}

// an `asset_id = '...'` qual that can use the single-asset endpoint
pub(crate) fn asset_id_lookup(quals: &[QualSpec]) -> Option<String> {
    quals.iter().find_map(|q| match (&q.value, q.use_or) {
        (QualValue::One(Scalar::Str(id)), false)
            if q.field == "asset_id"
                && q.operator == "="
                && id.len() == 32
                && id.bytes().all(|b| b.is_ascii_hexdigit()) =>
        {
            Some(id.clone())
        }
        _ => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expr(quals: &[QualSpec]) -> Option<String> {
        build_expression(quals).0
    }

    fn one(field: &str, op: &str, value: Scalar) -> Option<String> {
        expr(&[QualSpec::new(field, op, value)])
    }

    fn s(v: &str) -> Scalar {
        Scalar::Str(v.to_owned())
    }

    // 2024-01-01T00:00:00Z
    const JAN1: i64 = 1_704_067_200;

    #[test]
    fn string_equality_fields() {
        assert_eq!(
            one("public_id", "=", s("a/b")).unwrap(),
            r#"public_id="a/b""#
        );
        assert_eq!(one("asset_id", "=", s("x")).unwrap(), r#"asset_id="x""#);
        assert_eq!(
            one("asset_folder", "=", s("products")).unwrap(),
            r#"asset_folder="products""#
        );
        for field in [
            "resource_type",
            "type",
            "format",
            "moderation_status",
            "status",
        ] {
            assert_eq!(
                one(field, "=", s("value")).unwrap(),
                format!(r#"{field}="value""#)
            );
        }
    }

    #[test]
    fn escaping_quotes_and_backslashes() {
        assert_eq!(
            one("public_id", "=", s(r#"say "hi"\now"#)).unwrap(),
            r#"public_id="say \"hi\"\\now""#
        );
    }

    #[test]
    fn like_prefix_pushdown() {
        assert_eq!(
            one("public_id", "~~", s("prod%")).unwrap(),
            "public_id:prod*"
        );
        assert_eq!(
            one("public_id", "~~", s("shoes/red-1.%")).unwrap(),
            "public_id:shoes/red-1.*"
        );
        // '_' is a single-char wildcard: truncate there, keeping a superset
        assert_eq!(
            one("public_id", "~~", s("my_shoe%")).unwrap(),
            "public_id:my*"
        );
        // inner wildcard: push only the literal prefix
        assert_eq!(one("public_id", "~~", s("a%b%")).unwrap(), "public_id:a*");
        // unsafe characters truncate too
        assert_eq!(one("public_id", "~~", s("a b%")).unwrap(), "public_id:a*");
    }

    #[test]
    fn like_not_pushed() {
        // leading wildcard
        assert_eq!(one("public_id", "~~", s("%shoe")), None);
        // no wildcard at all
        assert_eq!(one("public_id", "~~", s("shoe")), None);
        // leading negation sign
        assert_eq!(one("public_id", "~~", s("-x%")), None);
        // escaped wildcard
        assert_eq!(one("public_id", "~~", s(r"\%x%")), None);
        // only public_id supports prefix search here
        assert_eq!(one("asset_folder", "~~", s("prod%")), None);
        // not like
        assert_eq!(one("public_id", "!~~", s("prod%")), None);
    }

    #[test]
    fn numeric_ranges() {
        for op in ["<", "<=", ">", ">="] {
            assert_eq!(
                one("bytes", op, Scalar::Int(2_000_000)).unwrap(),
                format!("bytes{op}2000000")
            );
        }
        assert_eq!(
            one("width", "=", Scalar::Int(800)).unwrap(),
            "width>=800 AND width<=800"
        );
        assert_eq!(
            one("height", ">", Scalar::Float(10.5)).unwrap(),
            "height>=10"
        );
        assert_eq!(
            one("height", "<", Scalar::Float(10.5)).unwrap(),
            "height<=11"
        );
        assert_eq!(
            one("height", "=", Scalar::Float(10.5)).unwrap(),
            "height>=10 AND height<=11"
        );
        assert_eq!(one("bytes", "<>", Scalar::Int(1)), None);
        assert_eq!(one("bytes", ">", Scalar::Float(f64::NAN)), None);
        assert_eq!(one("bytes", ">", s("1")), None);
    }

    #[test]
    fn date_ranges() {
        let ts = Scalar::Timestamp(JAN1 * 1_000_000);
        assert_eq!(
            one("created_at", ">", ts.clone()).unwrap(),
            r#"created_at>="2024-01-01T00:00:00Z""#
        );
        assert_eq!(
            one("created_at", "<=", ts.clone()).unwrap(),
            r#"created_at<="2024-01-01T00:00:00Z""#
        );
        assert_eq!(
            one("created_at", "=", ts).unwrap(),
            r#"created_at>="2024-01-01T00:00:00Z" AND created_at<="2024-01-01T00:00:00Z""#
        );
        // sub-second values widen to the enclosing seconds
        let frac = Scalar::Timestamp(JAN1 * 1_000_000 + 500_000);
        assert_eq!(
            one("created_at", ">=", frac.clone()).unwrap(),
            r#"created_at>="2024-01-01T00:00:00Z""#
        );
        assert_eq!(
            one("created_at", "<", frac).unwrap(),
            r#"created_at<="2024-01-01T00:00:01Z""#
        );
        assert_eq!(
            one("created_at", ">=", Scalar::Date(JAN1)).unwrap(),
            r#"created_at>="2024-01-01T00:00:00Z""#
        );
        // pre-epoch values floor correctly
        assert_eq!(
            one("created_at", ">", Scalar::Timestamp(-1)).unwrap(),
            r#"created_at>="1969-12-31T23:59:59Z""#
        );
    }

    #[test]
    fn in_lists() {
        assert_eq!(
            expr(&[QualSpec::any("format", vec![s("jpg"), s("png")])]).unwrap(),
            r#"(format="jpg" OR format="png")"#
        );
        // non-string members or non-eq fields aren't pushed
        assert_eq!(
            expr(&[QualSpec::any("format", vec![s("jpg"), Scalar::Int(1)])]),
            None
        );
        assert_eq!(expr(&[QualSpec::any("bytes", vec![Scalar::Int(1)])]), None);
        assert_eq!(expr(&[QualSpec::any("format", vec![])]), None);
        // `<> all (...)` (not in) is not pushed
        let mut not_in = QualSpec::any("format", vec![s("jpg")]);
        not_in.operator = "<>".into();
        not_in.use_or = false;
        assert_eq!(expr(&[not_in]), None);
    }

    #[test]
    fn tags_contains() {
        assert_eq!(one("tags", "?", s("sale")).unwrap(), r#"tags="sale""#);
        assert_eq!(one("context", "?", s("sale")), None);
    }

    #[test]
    fn unsupported_quals_left_unpushed() {
        assert_eq!(one("display_name", "=", s("x")), None);
        assert_eq!(one("public_id", "<>", s("x")), None);
        assert_eq!(one("public_id", "=", Scalar::Int(1)), None);
        assert_eq!(one("status", "=", Scalar::Bool(true)), None);
        assert_eq!(one("secure_url", "=", s("x")), None);
        // a scalar OR'ed qual can't be represented
        let mut q = QualSpec::new("format", "=", s("jpg"));
        q.use_or = true;
        assert_eq!(expr(&[q]), None);
    }

    #[test]
    fn multiple_quals_join_with_and() {
        let quals = [
            QualSpec::new("bytes", ">", Scalar::Int(2_000_000)),
            QualSpec::new("display_name", "=", s("ignored")),
            QualSpec::any("format", vec![s("jpg"), s("png")]),
        ];
        let (expr, fields) = build_expression(&quals);
        assert_eq!(
            expr.unwrap(),
            r#"bytes>2000000 AND (format="jpg" OR format="png")"#
        );
        assert_eq!(fields, vec!["bytes", "format"]);
    }

    #[test]
    fn no_quals() {
        assert_eq!(build_expression(&[]), (None, vec![]));
    }

    #[test]
    fn sort_pushdown() {
        let sorts = vec![
            ("created_at".to_string(), true),
            ("public_id".to_string(), false),
            ("width".to_string(), false),
            ("bytes".to_string(), false),
        ];
        assert_eq!(
            build_sort_by(&sorts),
            vec![
                ("created_at".to_string(), "desc"),
                ("public_id".to_string(), "asc"),
            ]
        );
        assert!(build_sort_by(&[("width".to_string(), false)]).is_empty());
    }

    #[test]
    fn search_body() {
        let req = SearchRequest {
            expression: Some(r#"public_id:shoe*"#.into()),
            sort_by: vec![("created_at".into(), "desc")],
            with_field: vec!["tags".into()],
        };
        let body: JsonValue = serde_json::from_str(&req.body(3, None)).unwrap();
        assert_eq!(
            body,
            json!({
                "expression": "public_id:shoe*",
                "sort_by": [{"created_at": "desc"}],
                "max_results": 3,
                "with_field": ["tags"],
            })
        );

        let body: JsonValue =
            serde_json::from_str(&SearchRequest::default().body(500, Some("abc"))).unwrap();
        assert_eq!(body, json!({"max_results": 500, "next_cursor": "abc"}));
    }

    #[test]
    fn with_field_only_for_selected_columns() {
        assert_eq!(
            with_fields(["public_id", "metadata", "tags", "tags"]),
            vec!["metadata", "tags"]
        );
        assert!(with_fields(["public_id", "attrs"]).is_empty());
    }

    #[test]
    fn asset_id_single_lookup() {
        let id = "0123456789abcdef0123456789abcdef";
        assert_eq!(
            asset_id_lookup(&[QualSpec::new("asset_id", "=", s(id))]),
            Some(id.to_string())
        );
        // not an asset id shape: fall back to search
        assert_eq!(
            asset_id_lookup(&[QualSpec::new("asset_id", "=", s("image"))]),
            None
        );
        assert_eq!(
            asset_id_lookup(&[QualSpec::any("asset_id", vec![s(id)])]),
            None
        );
    }
}
