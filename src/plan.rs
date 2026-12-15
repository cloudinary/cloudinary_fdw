// Which requests a scan of a non-search object makes, and how a response
// becomes rows. Pure: no host imports, so it is unit-tested on the native
// target.
//
// A scan is a list of fetches, each a GET path whose cursor is followed to
// the end. Like expression.rs, anything pushed down from the quals may widen
// the result but never narrow it, since Postgres re-checks every qual.
//
// ref: https://cloudinary.com/documentation/admin_api

use chrono::{DateTime, Days, Months, NaiveDate};
use serde_json::Value as JsonValue;

use crate::expression::{MAX_RESULTS, QualSpec, QualValue, Scalar};
use crate::mapping::percent_encode;
use crate::objects::Object;

// largest page of derived assets the single-asset endpoint returns
pub(crate) const MAX_DERIVED: u32 = 100;

// the resource types `tags` lists when no resource_type filter is given
const RESOURCE_TYPES: [&str; 3] = ["image", "video", "raw"];

// one request stream: a path whose cursor is followed, plus fields copied
// into every row it returns (e.g. the asset_id of a per-asset listing)
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Fetch {
    pub path: String,
    pub extra: Vec<(&'static str, String)>,
}

impl Fetch {
    fn new(path: String) -> Self {
        Self {
            path,
            extra: Vec::new(),
        }
    }

    fn with(mut self, key: &'static str, value: &str) -> Self {
        self.extra.push((key, value.to_owned()));
        self
    }

    // the path of one page, with the cursor (if any) appended
    pub(crate) fn page_path(&self, cursor_key: &str, cursor: Option<&str>) -> String {
        match cursor {
            Some(c) => {
                let sep = if self.path.contains('?') { '&' } else { '?' };
                format!("{}{sep}{cursor_key}={}", self.path, percent_encode(c))
            }
            None => self.path.clone(),
        }
    }
}

// The fetches for a scan of `object`. `today` is the current UTC date, used
// for the usage history window. Assets use the Search API instead.
pub(crate) fn fetches(
    object: Object,
    quals: &[QualSpec],
    today: NaiveDate,
) -> Result<Vec<Fetch>, String> {
    let one = |path: String| Ok(vec![Fetch::new(path)]);
    match object {
        Object::Assets => Err("assets scans use the Search API".to_owned()),
        Object::Folders => one(format!("folders/search?max_results={MAX_RESULTS}")),
        Object::MetadataFields => one("metadata_fields".to_owned()),
        Object::Usage => one("usage".to_owned()),
        Object::UsageHistory => Ok(usage_dates(quals, today)
            .into_iter()
            .map(|d| Fetch::new(format!("usage?date={}", d.format("%Y-%m-%d"))))
            .collect()),
        Object::UploadPresets => one(format!("upload_presets?max_results={MAX_RESULTS}")),
        Object::UploadMappings => one(format!("upload_mappings?max_results={MAX_RESULTS}")),
        Object::Transformations => one(format!("transformations?max_results={MAX_RESULTS}")),
        Object::StreamingProfiles => one("streaming_profiles".to_owned()),
        Object::Triggers => one("triggers".to_owned()),
        Object::Tags => Ok(tag_fetches(quals)),
        Object::AssetDerived | Object::AssetVersions => {
            let ids = asset_ids(quals).ok_or_else(|| {
                format!(
                    "{} needs an asset_id filter: where asset_id = '...', where asset_id \
                     in (...), or a lateral subquery per asset (a plain join can't pass \
                     asset_id down; see the docs)",
                    object.name()
                )
            })?;
            let query = if object == Object::AssetDerived {
                format!("max_results={MAX_DERIVED}")
            } else {
                "versions=true".to_owned()
            };
            Ok(ids
                .iter()
                .map(|id| {
                    Fetch::new(format!("resources/{}?{query}", percent_encode(id)))
                        .with("asset_id", id)
                })
                .collect())
        }
    }
}

// the calendar date of a date or timestamp qual value (timestamps floor)
fn date_of(value: &Scalar) -> Option<NaiveDate> {
    let secs = match value {
        Scalar::Date(secs) => *secs,
        Scalar::Timestamp(micros) => micros.div_euclid(1_000_000),
        Scalar::Str(s) => return NaiveDate::parse_from_str(s, "%Y-%m-%d").ok(),
        _ => return None,
    };
    DateTime::from_timestamp(secs, 0).map(|t| t.date_naive())
}

// Dates to request from the usage endpoint, newest first. It reports one day
// per request, from three months ago up to yesterday; `date` quals narrow
// that window. Unfiltered, a scan asks for every day in it, which
// `max_pages` caps (newest days first).
pub(crate) fn usage_dates(quals: &[QualSpec], today: NaiveDate) -> Vec<NaiveDate> {
    let (Some(mut lo), Some(mut hi)) = (
        today.checked_sub_months(Months::new(3)),
        today.checked_sub_days(Days::new(1)),
    ) else {
        return Vec::new();
    };
    let mut listed: Option<Vec<NaiveDate>> = None;

    for q in quals.iter().filter(|q| q.field == "date") {
        match (&q.value, q.operator.as_str(), q.use_or) {
            (QualValue::One(v), op, false) => {
                let Some(d) = date_of(v) else { continue };
                // a timestamp bound covers its whole day, so a strict
                // comparison only excludes the day itself for a date
                let strict = matches!(v, Scalar::Date(_) | Scalar::Str(_));
                match op {
                    "=" => listed = Some(vec![d]),
                    ">=" => lo = lo.max(d),
                    ">" if strict => lo = lo.max(d.succ_opt().unwrap_or(d)),
                    ">" => lo = lo.max(d),
                    "<=" | "<" if !strict => hi = hi.min(d),
                    "<=" => hi = hi.min(d),
                    "<" => hi = hi.min(d.pred_opt().unwrap_or(d)),
                    _ => {}
                }
            }
            (QualValue::List(values), "=", true) => {
                if let Some(dates) = values.iter().map(date_of).collect::<Option<Vec<_>>>() {
                    listed = Some(dates);
                }
            }
            _ => {}
        }
    }

    let mut dates: Vec<NaiveDate> = match listed {
        Some(dates) => dates.into_iter().filter(|d| lo <= *d && *d <= hi).collect(),
        None => lo.iter_days().take_while(|d| *d <= hi).collect(),
    };
    dates.sort_unstable_by(|a, b| b.cmp(a));
    dates.dedup();
    dates
}

// the literal prefix of a LIKE pattern, if it ends in a wildcard
fn like_prefix(pattern: &str) -> Option<&str> {
    let end = pattern.find(['%', '_', '\\'])?;
    Some(&pattern[..end]).filter(|p| !p.is_empty())
}

// One tags listing per resource type, narrowed by `resource_type` and by a
// tag prefix from `tag = '...'` or `tag like '...%'`.
fn tag_fetches(quals: &[QualSpec]) -> Vec<Fetch> {
    let mut types: Vec<&str> = RESOURCE_TYPES.to_vec();
    let mut prefix: Option<&str> = None;
    for q in quals {
        match (q.field.as_str(), q.operator.as_str(), &q.value, q.use_or) {
            ("resource_type", "=", QualValue::One(Scalar::Str(t)), false) => {
                types.retain(|rt| rt == t)
            }
            ("resource_type", "=", QualValue::List(values), true) => types.retain(|rt| {
                values
                    .iter()
                    .any(|v| matches!(v, Scalar::Str(t) if t == rt))
            }),
            ("tag", "=", QualValue::One(Scalar::Str(t)), false) if !t.is_empty() => {
                prefix = Some(t)
            }
            ("tag", "~~", QualValue::One(Scalar::Str(p)), false) if prefix.is_none() => {
                prefix = like_prefix(p)
            }
            _ => {}
        }
    }
    types
        .into_iter()
        .map(|rt| {
            let mut path = format!("tags/{rt}?max_results={MAX_RESULTS}");
            if let Some(p) = prefix {
                path.push_str(&format!("&prefix={}", percent_encode(p)));
            }
            Fetch::new(path).with("resource_type", rt)
        })
        .collect()
}

fn is_asset_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

// Asset IDs from `asset_id = '...'` or `asset_id in (...)`, in order and
// without duplicates; `None` when there is no such qual. IDs that aren't
// well formed can't match, so they are dropped rather than requested.
pub(crate) fn asset_ids(quals: &[QualSpec]) -> Option<Vec<String>> {
    let values: Vec<&Scalar> = quals
        .iter()
        .filter(|q| q.field == "asset_id" && q.operator == "=")
        .find_map(|q| match (&q.value, q.use_or) {
            (QualValue::One(v), false) => Some(vec![v]),
            (QualValue::List(vs), true) => Some(vs.iter().collect()),
            _ => None,
        })?;
    let mut ids: Vec<String> = Vec::new();
    for v in values {
        if let Scalar::Str(id) = v
            && is_asset_id(id)
            && !ids.contains(id)
        {
            ids.push(id.clone());
        }
    }
    Some(ids)
}

// Rows and next cursor from one response. Bare strings (tags) become
// objects, and the fetch's extra fields are added to every row.
pub(crate) fn rows_of(
    object: Object,
    resp: JsonValue,
    extra: &[(&'static str, String)],
) -> (Vec<JsonValue>, Option<String>) {
    let cursor = resp
        .get(object.cursor_key())
        .and_then(JsonValue::as_str)
        .map(str::to_owned);
    let rows = match object.rows_key() {
        Some(key) => match resp.get(key) {
            Some(JsonValue::Array(rows)) => rows.clone(),
            _ => Vec::new(),
        },
        None => vec![resp],
    };
    let rows = rows
        .into_iter()
        .map(|row| {
            let mut row = match (row, object.scalar_row_key()) {
                (JsonValue::String(s), Some(key)) => serde_json::json!({ key: s }),
                (row, _) => row,
            };
            if let Some(map) = row.as_object_mut() {
                for (k, v) in extra {
                    map.insert((*k).to_owned(), JsonValue::String(v.clone()));
                }
            }
            row
        })
        .collect();
    (rows, cursor)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn s(v: &str) -> Scalar {
        Scalar::Str(v.to_owned())
    }

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    // seconds since epoch of a date, as Postgres sends a date qual
    fn date(s: &str) -> Scalar {
        Scalar::Date(day(s).and_hms_opt(0, 0, 0).unwrap().and_utc().timestamp())
    }

    fn paths(fetches: &[Fetch]) -> Vec<&str> {
        fetches.iter().map(|f| f.path.as_str()).collect()
    }

    const ID1: &str = "1931331b5242d730d08aa480cd1063ae";
    const ID2: &str = "aaaabbbbccccddddeeeeffff00001111";

    #[test]
    fn single_endpoint_objects() {
        let today = day("2026-11-02");
        let f = fetches(Object::UploadPresets, &[], today).unwrap();
        assert_eq!(paths(&f), ["upload_presets?max_results=500"]);
        let f = fetches(Object::Triggers, &[], today).unwrap();
        assert_eq!(paths(&f), ["triggers"]);
        let f = fetches(Object::Folders, &[], today).unwrap();
        assert_eq!(paths(&f), ["folders/search?max_results=500"]);
        assert!(fetches(Object::Assets, &[], today).is_err());
    }

    #[test]
    fn page_path_appends_cursor() {
        let f = Fetch::new("tags/image?max_results=500".into());
        assert_eq!(
            f.page_path("next_cursor", None),
            "tags/image?max_results=500"
        );
        assert_eq!(
            f.page_path("next_cursor", Some("a b")),
            "tags/image?max_results=500&next_cursor=a%20b"
        );
        let f = Fetch::new("triggers".into());
        assert_eq!(
            f.page_path("next_cursor", Some("c")),
            "triggers?next_cursor=c"
        );
    }

    #[test]
    fn usage_window_unfiltered_is_three_months_newest_first() {
        let dates = usage_dates(&[], day("2026-11-02"));
        assert_eq!(dates.first(), Some(&day("2026-11-01")));
        assert_eq!(dates.last(), Some(&day("2026-08-02")));
        assert_eq!(dates.len(), 92);
    }

    #[test]
    fn usage_range_and_equality() {
        let today = day("2026-11-02");
        let q = [
            QualSpec::new("date", ">=", date("2026-10-01")),
            QualSpec::new("date", "<", date("2026-10-04")),
        ];
        assert_eq!(
            usage_dates(&q, today),
            [day("2026-10-03"), day("2026-10-02"), day("2026-10-01")]
        );

        let q = [QualSpec::new("date", ">", date("2026-10-30"))];
        assert_eq!(
            usage_dates(&q, today),
            [day("2026-11-01"), day("2026-10-31")]
        );

        let q = [QualSpec::new("date", "=", date("2026-10-15"))];
        assert_eq!(usage_dates(&q, today), [day("2026-10-15")]);
    }

    #[test]
    fn usage_dates_outside_the_window_are_dropped() {
        let today = day("2026-11-02");
        // today and earlier than three months ago return errors from the API
        let q = [QualSpec::any(
            "date",
            vec![
                date("2026-11-02"),
                date("2026-10-15"),
                date("2026-01-01"),
                date("2026-10-15"),
            ],
        )];
        assert_eq!(usage_dates(&q, today), [day("2026-10-15")]);
        let q = [QualSpec::new("date", ">=", date("2027-01-01"))];
        assert!(usage_dates(&q, today).is_empty());
    }

    #[test]
    fn usage_timestamp_bounds_widen_to_whole_days() {
        let today = day("2026-11-02");
        // a timestamp bound keeps its own day; Postgres drops it if needed
        let noon = day("2026-10-30").and_hms_opt(12, 0, 0).unwrap().and_utc();
        let q = [QualSpec::new(
            "date",
            ">",
            Scalar::Timestamp(noon.timestamp_micros()),
        )];
        assert_eq!(
            usage_dates(&q, today),
            [day("2026-11-01"), day("2026-10-31"), day("2026-10-30")]
        );
    }

    #[test]
    fn usage_fetch_paths() {
        let q = [QualSpec::new("date", "=", date("2026-10-15"))];
        let f = fetches(Object::UsageHistory, &q, day("2026-11-02")).unwrap();
        assert_eq!(paths(&f), ["usage?date=2026-10-15"]);
    }

    #[test]
    fn tags_per_resource_type_with_prefix() {
        let today = day("2026-11-02");
        let f = fetches(Object::Tags, &[], today).unwrap();
        assert_eq!(
            paths(&f),
            [
                "tags/image?max_results=500",
                "tags/video?max_results=500",
                "tags/raw?max_results=500"
            ]
        );
        assert_eq!(f[1].extra, [("resource_type", "video".to_owned())]);

        let q = [
            QualSpec::new("resource_type", "=", s("image")),
            QualSpec::new("tag", "~~", s("sale 2026%")),
        ];
        let f = fetches(Object::Tags, &q, today).unwrap();
        assert_eq!(paths(&f), ["tags/image?max_results=500&prefix=sale%202026"]);

        let q = [QualSpec::any("resource_type", vec![s("video"), s("raw")])];
        assert_eq!(fetches(Object::Tags, &q, today).unwrap().len(), 2);

        let q = [QualSpec::new("resource_type", "=", s("audio"))];
        assert!(fetches(Object::Tags, &q, today).unwrap().is_empty());
    }

    #[test]
    fn tag_like_without_literal_prefix_lists_everything() {
        let q = [QualSpec::new("tag", "~~", s("%sale"))];
        let f = fetches(Object::Tags, &q, day("2026-11-02")).unwrap();
        assert_eq!(f[0].path, "tags/image?max_results=500");
        assert_eq!(like_prefix("sale"), None);
        assert_eq!(like_prefix("sa_e%"), Some("sa"));
    }

    #[test]
    fn per_asset_objects_need_an_asset_id() {
        let today = day("2026-11-02");
        let err = fetches(Object::AssetDerived, &[], today).unwrap_err();
        assert!(
            err.contains("asset_derived needs an asset_id filter"),
            "{err}"
        );

        let q = [QualSpec::new("asset_id", "=", s(ID1))];
        let f = fetches(Object::AssetDerived, &q, today).unwrap();
        assert_eq!(
            paths(&f),
            [format!("resources/{ID1}?max_results=100").as_str()]
        );
        assert_eq!(f[0].extra, [("asset_id", ID1.to_owned())]);

        let q = [QualSpec::any(
            "asset_id",
            vec![s(ID1), s(ID2), s(ID1), s("bad")],
        )];
        let f = fetches(Object::AssetVersions, &q, today).unwrap();
        assert_eq!(
            paths(&f),
            [
                format!("resources/{ID1}?versions=true").as_str(),
                format!("resources/{ID2}?versions=true").as_str()
            ]
        );

        // a filter that can't match makes no requests
        let q = [QualSpec::new("asset_id", "=", s("nope"))];
        assert!(
            fetches(Object::AssetVersions, &q, today)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn rows_of_wraps_strings_and_adds_extra_fields() {
        let resp = json!({"tags": ["a", "b"], "next_cursor": "c1"});
        let (rows, cursor) = rows_of(Object::Tags, resp, &[("resource_type", "image".into())]);
        assert_eq!(
            rows,
            [
                json!({"tag": "a", "resource_type": "image"}),
                json!({"tag": "b", "resource_type": "image"})
            ]
        );
        assert_eq!(cursor.as_deref(), Some("c1"));
    }

    #[test]
    fn rows_of_derived_uses_its_own_cursor() {
        let resp = json!({
            "asset_id": ID1,
            "next_cursor": "not-for-derived",
            "derived": [{"id": "d1", "bytes": 10}],
            "derived_next_cursor": "d2"
        });
        let (rows, cursor) = rows_of(Object::AssetDerived, resp, &[("asset_id", ID1.into())]);
        assert_eq!(rows, [json!({"id": "d1", "bytes": 10, "asset_id": ID1})]);
        assert_eq!(cursor.as_deref(), Some("d2"));
    }

    #[test]
    fn rows_of_single_object_and_missing_key() {
        let (rows, cursor) = rows_of(Object::UsageHistory, json!({"plan": "Free"}), &[]);
        assert_eq!(rows, [json!({"plan": "Free"})]);
        assert_eq!(cursor, None);
        let (rows, _) = rows_of(Object::AssetVersions, json!({"asset_id": ID1}), &[]);
        assert!(rows.is_empty());
    }
}
