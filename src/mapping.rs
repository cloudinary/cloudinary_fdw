// Convert Cloudinary JSON objects to Postgres cells, and `update` rows back
// into Admin API form parameters. Pure: no host imports.

use chrono::{DateTime, NaiveDate};
use serde_json::Value as JsonValue;

use crate::objects::Object;

// target column type, decoupled from the host `TypeOid`
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ColType {
    Bool,
    I8,
    I16,
    F32,
    I32,
    F64,
    I64,
    Numeric,
    String,
    Date,
    Timestamp,
    Timestamptz,
    Json,
    Other(String),
}

// a cell value, decoupled from the host `Cell`
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Out {
    Bool(bool),
    I8(i8),
    I16(i16),
    F32(f32),
    I32(i32),
    F64(f64),
    I64(i64),
    Numeric(f64),
    String(String),
    // seconds since Unix epoch
    Date(i64),
    // microseconds since Unix epoch
    Timestamp(i64),
    Timestamptz(i64),
    Json(String),
}

fn json_kind(v: &JsonValue) -> &'static str {
    match v {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "boolean",
        JsonValue::Number(_) => "number",
        JsonValue::String(_) => "string",
        JsonValue::Array(_) => "array",
        JsonValue::Object(_) => "object",
    }
}

// integers may arrive as whole floats, e.g. `"usage": 1234.0`
fn as_int(v: &JsonValue) -> Option<i64> {
    v.as_i64().or_else(|| {
        v.as_f64()
            .filter(|f| f.fract() == 0.0 && f.abs() < i64::MAX as f64)
            .map(|f| f as i64)
    })
}

// microseconds since Unix epoch, from RFC 3339 or a bare `YYYY-MM-DD`
fn parse_micros(s: &str) -> Option<i64> {
    if let Ok(t) = DateTime::parse_from_rfc3339(s) {
        return Some(t.timestamp_micros());
    }
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|t| t.and_utc().timestamp_micros())
}

// Search results return `context` as a flat object, while the single-asset
// endpoint nests it under `custom`; expose both as the flat form
fn normalize_context(v: &JsonValue) -> JsonValue {
    match v.as_object() {
        Some(map) if map.len() == 1 => match map.get("custom") {
            Some(inner @ JsonValue::Object(_)) => inner.clone(),
            _ => v.clone(),
        },
        _ => v.clone(),
    }
}

// look up the source value for a column; missing keys and JSON null map to
// SQL NULL rather than an error
fn source<'a>(object: Object, src: &'a JsonValue, col: &str) -> Option<&'a JsonValue> {
    let key = |k: &str| {
        src.as_object()
            .and_then(|m| m.get(k))
            .filter(|v| !v.is_null())
    };
    match (object, col) {
        _ if object.column_pointer(col).is_some() => src
            .pointer(object.column_pointer(col)?)
            .filter(|v| !v.is_null()),
        // clouds in fixed folder mode report `folder` instead of `asset_folder`
        (Object::Assets, "asset_folder") => key("asset_folder").or_else(|| key("folder")),
        _ => key(col),
    }
}

pub(crate) fn column_value(
    object: Object,
    src: &JsonValue,
    col: &str,
    col_type: &ColType,
) -> Result<Option<Out>, String> {
    // `attrs` always holds the raw API object
    if col == "attrs" {
        return Ok(Some(Out::Json(src.to_string())));
    }

    let Some(v) = source(object, src, col) else {
        // check the type even for NULLs so a bad schema fails on the first row
        if let ColType::Other(name) = col_type {
            return Err(unsupported(col, name));
        }
        return Ok(None);
    };

    let mismatch = || {
        format!(
            "column '{col}' expects {} but Cloudinary returned a {}",
            type_name(col_type),
            json_kind(v)
        )
    };
    let out_of_range = || format!("column '{col}' value {v} is out of range");

    let out = match col_type {
        ColType::Bool => Out::Bool(v.as_bool().ok_or_else(mismatch)?),
        ColType::I8 => Out::I8(
            as_int(v)
                .ok_or_else(mismatch)?
                .try_into()
                .map_err(|_| out_of_range())?,
        ),
        ColType::I16 => Out::I16(
            as_int(v)
                .ok_or_else(mismatch)?
                .try_into()
                .map_err(|_| out_of_range())?,
        ),
        ColType::I32 => Out::I32(
            as_int(v)
                .ok_or_else(mismatch)?
                .try_into()
                .map_err(|_| out_of_range())?,
        ),
        ColType::I64 => Out::I64(as_int(v).ok_or_else(mismatch)?),
        ColType::F32 => Out::F32(v.as_f64().ok_or_else(mismatch)? as f32),
        ColType::F64 => Out::F64(v.as_f64().ok_or_else(mismatch)?),
        ColType::Numeric => Out::Numeric(v.as_f64().ok_or_else(mismatch)?),
        // text accepts any value; non-strings are rendered as JSON
        ColType::String => Out::String(match v {
            JsonValue::String(s) => s.clone(),
            other => other.to_string(),
        }),
        ColType::Date => {
            let s = v.as_str().ok_or_else(mismatch)?;
            let micros = parse_micros(s).ok_or_else(|| bad_date(col, s))?;
            Out::Date(micros.div_euclid(1_000_000))
        }
        ColType::Timestamp | ColType::Timestamptz => {
            let s = v.as_str().ok_or_else(mismatch)?;
            let micros = parse_micros(s).ok_or_else(|| bad_date(col, s))?;
            if *col_type == ColType::Timestamp {
                Out::Timestamp(micros)
            } else {
                Out::Timestamptz(micros)
            }
        }
        ColType::Json => {
            if object == Object::Assets && col == "context" {
                Out::Json(normalize_context(v).to_string())
            } else {
                Out::Json(v.to_string())
            }
        }
        ColType::Other(name) => return Err(unsupported(col, name)),
    };
    Ok(Some(out))
}

fn unsupported(col: &str, type_name: &str) -> String {
    format!("column '{col}' has unsupported type '{type_name}'")
}

fn bad_date(col: &str, s: &str) -> String {
    format!("column '{col}': cannot parse '{s}' as a date or timestamp")
}

fn type_name(t: &ColType) -> &str {
    match t {
        ColType::Bool => "boolean",
        ColType::I8 => "\"char\"",
        ColType::I16 => "smallint",
        ColType::F32 => "real",
        ColType::I32 => "integer",
        ColType::F64 => "double precision",
        ColType::I64 => "bigint",
        ColType::Numeric => "numeric",
        ColType::String => "text",
        ColType::Date => "date",
        ColType::Timestamp => "timestamp",
        ColType::Timestamptz => "timestamptz",
        ColType::Json => "jsonb",
        ColType::Other(name) => name,
    }
}

// ---------------------------------------------------------------------------
// update: jsonb column values -> Admin API form parameters
// ref: https://cloudinary.com/documentation/admin_api#update_details_of_an_existing_resource_by_asset_id
// ---------------------------------------------------------------------------

// `tags` must be a JSON array of strings; it replaces the asset's tag set
pub(crate) fn tags_param(v: &JsonValue) -> Result<String, String> {
    let arr = v
        .as_array()
        .ok_or("tags must be a JSON array of strings, e.g. '[\"sale\"]'")?;
    let tags = arr
        .iter()
        .map(|t| match t.as_str() {
            Some(s) if !s.is_empty() && !s.contains(',') => Ok(s),
            Some(s) => Err(format!(
                "invalid tag '{s}': tags must be non-empty and contain no commas"
            )),
            None => Err(format!("tags must be strings, got a {}", json_kind(t))),
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(tags.join(","))
}

// escape the characters Cloudinary treats as separators in `key=value|...`
fn escape_pair_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if matches!(c, '\\' | '=' | '"' | '|') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

// `context` and `metadata` must be flat JSON objects, sent as
// `key=value|key2=value2`. Metadata multi-select values may be arrays of
// strings, sent as `key=["a","b"]`.
pub(crate) fn pairs_param(col: &str, v: &JsonValue) -> Result<String, String> {
    let map = v
        .as_object()
        .ok_or_else(|| format!("{col} must be a flat JSON object"))?;
    let mut pairs = Vec::with_capacity(map.len());
    for (key, value) in map {
        if key.is_empty() || key.contains(['=', '|', '\\', '"']) {
            return Err(format!(
                "{col} key '{key}' is empty or contains = | \\ or \""
            ));
        }
        let rendered = match value {
            JsonValue::String(s) => escape_pair_value(s),
            JsonValue::Number(n) => n.to_string(),
            JsonValue::Bool(b) => b.to_string(),
            JsonValue::Array(items) if col == "metadata" => {
                if !items.iter().all(|i| i.is_string()) {
                    return Err(format!(
                        "metadata '{key}' must be a string, number, boolean or array of strings"
                    ));
                }
                value.to_string()
            }
            other => {
                return Err(format!(
                    "{col} must be a flat JSON object; '{key}' is a {}",
                    json_kind(other)
                ));
            }
        };
        pairs.push(format!("{key}={rendered}"));
    }
    Ok(pairs.join("|"))
}

// percent-encode everything outside the RFC 3986 unreserved set
pub(crate) fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

pub(crate) fn form_encode(params: &[(String, String)]) -> String {
    params
        .iter()
        .map(|(k, v)| format!("{}={}", percent_encode(k), percent_encode(v)))
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn val(src: &JsonValue, col: &str, t: ColType) -> Result<Option<Out>, String> {
        column_value(Object::Assets, src, col, &t)
    }

    #[test]
    fn same_name_columns() {
        let src = json!({
            "public_id": "shoes/red",
            "bytes": 2_500_000,
            "width": 800,
            "duration": 12.5,
            "created_at": "2024-01-15T10:20:30Z",
        });
        assert_eq!(
            val(&src, "public_id", ColType::String).unwrap(),
            Some(Out::String("shoes/red".into()))
        );
        assert_eq!(
            val(&src, "bytes", ColType::I64).unwrap(),
            Some(Out::I64(2_500_000))
        );
        assert_eq!(
            val(&src, "width", ColType::I32).unwrap(),
            Some(Out::I32(800))
        );
        assert_eq!(
            val(&src, "duration", ColType::F64).unwrap(),
            Some(Out::F64(12.5))
        );
        assert_eq!(
            val(&src, "created_at", ColType::Timestamptz).unwrap(),
            Some(Out::Timestamptz(1_705_314_030_000_000))
        );
        assert_eq!(
            val(&src, "created_at", ColType::Timestamp).unwrap(),
            Some(Out::Timestamp(1_705_314_030_000_000))
        );
        assert_eq!(
            val(&src, "created_at", ColType::Date).unwrap(),
            Some(Out::Date(1_705_314_030))
        );
    }

    #[test]
    fn null_and_missing_keys_are_null() {
        let src = json!({"width": null});
        assert_eq!(val(&src, "width", ColType::I32).unwrap(), None);
        assert_eq!(val(&src, "height", ColType::I32).unwrap(), None);
        assert_eq!(val(&src, "tags", ColType::Json).unwrap(), None);
        // a non-object source has no keys
        assert_eq!(val(&json!([1]), "width", ColType::I32).unwrap(), None);
    }

    #[test]
    fn asset_folder_falls_back_to_folder() {
        let fixed = json!({"folder": "samples"});
        let dynamic = json!({"asset_folder": "shoes", "folder": "ignored"});
        let s = |v| Some(Out::String(String::from(v)));
        assert_eq!(
            val(&fixed, "asset_folder", ColType::String).unwrap(),
            s("samples")
        );
        assert_eq!(
            val(&dynamic, "asset_folder", ColType::String).unwrap(),
            s("shoes")
        );
    }

    #[test]
    fn attrs_holds_raw_object() {
        let src = json!({"public_id": "a", "nested": {"x": [1, 2]}});
        assert_eq!(
            val(&src, "attrs", ColType::Json).unwrap(),
            Some(Out::Json(src.to_string()))
        );
    }

    #[test]
    fn json_columns_accept_arrays_and_objects() {
        let src = json!({"tags": ["sale", "summer"], "metadata": {"sku": "123"}});
        assert_eq!(
            val(&src, "tags", ColType::Json).unwrap(),
            Some(Out::Json(r#"["sale","summer"]"#.into()))
        );
        assert_eq!(
            val(&src, "metadata", ColType::Json).unwrap(),
            Some(Out::Json(r#"{"sku":"123"}"#.into()))
        );
    }

    #[test]
    fn context_is_normalized() {
        let nested = json!({"context": {"custom": {"alt": "Red shoe"}}});
        let flat = json!({"context": {"alt": "Red shoe"}});
        let expected = Some(Out::Json(r#"{"alt":"Red shoe"}"#.into()));
        assert_eq!(val(&nested, "context", ColType::Json).unwrap(), expected);
        assert_eq!(val(&flat, "context", ColType::Json).unwrap(), expected);
        // a real context key named `custom` alongside others is left alone
        let other = json!({"context": {"custom": {"a": "b"}, "alt": "x"}});
        assert_eq!(
            val(&other, "context", ColType::Json).unwrap(),
            Some(Out::Json(other["context"].to_string()))
        );
    }

    #[test]
    fn text_accepts_any_scalar() {
        let src = json!({"bytes": 12, "flag": true, "obj": {"a": 1}});
        assert_eq!(
            val(&src, "bytes", ColType::String).unwrap(),
            Some(Out::String("12".into()))
        );
        assert_eq!(
            val(&src, "flag", ColType::String).unwrap(),
            Some(Out::String("true".into()))
        );
        assert_eq!(
            val(&src, "obj", ColType::String).unwrap(),
            Some(Out::String(r#"{"a":1}"#.into()))
        );
    }

    #[test]
    fn nested_usage_fields() {
        let usage = json!({
            "plan": "Plus",
            "last_updated": "2024-01-15",
            "transformations": {"usage": 1234.0, "credits_usage": 1.2},
            "storage": {"usage": 5_000_000_000_i64, "credits_usage": 4.66},
            "bandwidth": {"usage": 7_000_000, "credits_usage": 0.01},
            "credits": {"usage": 5.87, "limit": 225, "used_percent": 2.6},
        });
        let col = |c: &str, t: ColType| column_value(Object::Usage, &usage, c, &t).unwrap();
        assert_eq!(
            col("plan", ColType::String),
            Some(Out::String("Plus".into()))
        );
        assert_eq!(col("credits_used", ColType::F64), Some(Out::F64(5.87)));
        assert_eq!(
            col("storage_bytes", ColType::I64),
            Some(Out::I64(5_000_000_000))
        );
        assert_eq!(
            col("bandwidth_bytes", ColType::I64),
            Some(Out::I64(7_000_000))
        );
        assert_eq!(col("transformations", ColType::I64), Some(Out::I64(1234)));
        assert_eq!(
            col("last_updated", ColType::Date),
            Some(Out::Date(1_705_276_800))
        );

        // a plan without credits leaves the column null
        let legacy = json!({"plan": "Free"});
        assert_eq!(
            column_value(Object::Usage, &legacy, "credits_used", &ColType::F64).unwrap(),
            None
        );
    }

    #[test]
    fn type_mismatch_errors() {
        let src = json!({"width": "wide", "bytes": 1.5, "mandatory": "yes", "small": 70000});
        let err = val(&src, "width", ColType::I32).unwrap_err();
        assert_eq!(
            err,
            "column 'width' expects integer but Cloudinary returned a string"
        );
        assert!(
            val(&src, "bytes", ColType::I64)
                .unwrap_err()
                .contains("bigint")
        );
        assert!(
            val(&src, "mandatory", ColType::Bool)
                .unwrap_err()
                .contains("boolean")
        );
        assert!(
            val(&src, "small", ColType::I16)
                .unwrap_err()
                .contains("out of range")
        );
        assert!(
            val(&src, "width", ColType::Timestamptz)
                .unwrap_err()
                .contains("cannot parse 'wide'")
        );
    }

    #[test]
    fn unsupported_type_names_column() {
        let err = val(&json!({"x": 1}), "x", ColType::Other("uuid".into())).unwrap_err();
        assert_eq!(err, "column 'x' has unsupported type 'uuid'");
        // even when the value is missing
        let err = val(&json!({}), "x", ColType::Other("inet".into())).unwrap_err();
        assert!(err.contains("'inet'"));
    }

    #[test]
    fn tags_param_validation() {
        assert_eq!(
            tags_param(&json!(["sale", "summer"])).unwrap(),
            "sale,summer"
        );
        assert_eq!(tags_param(&json!([])).unwrap(), "");
        assert!(tags_param(&json!("sale")).unwrap_err().contains("array"));
        assert!(
            tags_param(&json!(["a", 1]))
                .unwrap_err()
                .contains("strings")
        );
        assert!(tags_param(&json!(["a,b"])).unwrap_err().contains("commas"));
        assert!(tags_param(&json!([""])).is_err());
    }

    #[test]
    fn pairs_param_validation() {
        assert_eq!(
            pairs_param("context", &json!({"alt": "Red shoe", "n": 1, "b": true})).unwrap(),
            "alt=Red shoe|b=true|n=1"
        );
        assert_eq!(
            pairs_param("context", &json!({"caption": "a=b|c\"d\\"})).unwrap(),
            r#"caption=a\=b\|c\"d\\"#
        );
        assert_eq!(
            pairs_param("metadata", &json!({"colors": ["green", "red"]})).unwrap(),
            r#"colors=["green","red"]"#
        );
        assert!(pairs_param("context", &json!({"a": ["x"]})).is_err());
        assert!(pairs_param("metadata", &json!({"a": [1]})).is_err());
        assert!(pairs_param("context", &json!({"a": {"b": 1}})).is_err());
        assert!(pairs_param("context", &json!({"a": null})).is_err());
        assert!(pairs_param("context", &json!(["a"])).is_err());
        assert!(pairs_param("context", &json!({"a=b": "x"})).is_err());
    }

    #[test]
    fn form_encoding() {
        let params = vec![
            ("tags".to_string(), "sale,summer".to_string()),
            ("context".to_string(), "alt=Red shoe|n=1".to_string()),
        ];
        assert_eq!(
            form_encode(&params),
            "tags=sale%2Csummer&context=alt%3DRed%20shoe%7Cn%3D1"
        );
    }
}
