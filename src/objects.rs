// Registry of the Cloudinary objects this wrapper exposes as foreign tables.
//
// Each object knows the JSON key holding its rows, how it pages, the column
// definitions used by `import foreign schema`, and where nested response
// fields live. Which requests a scan makes is decided in `plan.rs`.
//
// ref: https://cloudinary.com/documentation/admin_api
// ref: https://cloudinary.com/documentation/search_method

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Object {
    Assets,
    Folders,
    MetadataFields,
    Usage,
    UsageHistory,
    UploadPresets,
    UploadMappings,
    Transformations,
    StreamingProfiles,
    Triggers,
    Tags,
    AssetDerived,
    AssetVersions,
}

pub(crate) const ALL: [Object; 13] = [
    Object::Assets,
    Object::Folders,
    Object::MetadataFields,
    Object::Usage,
    Object::UsageHistory,
    Object::UploadPresets,
    Object::UploadMappings,
    Object::Transformations,
    Object::StreamingProfiles,
    Object::Triggers,
    Object::Tags,
    Object::AssetDerived,
    Object::AssetVersions,
];

impl Object {
    pub(crate) fn parse(name: &str) -> Result<Self, String> {
        ALL.into_iter().find(|o| o.name() == name).ok_or_else(|| {
            let names = ALL.map(|o| o.name()).join(", ");
            format!("unsupported object '{name}', expected one of: {names}")
        })
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Object::Assets => "assets",
            Object::Folders => "folders",
            Object::MetadataFields => "metadata_fields",
            Object::Usage => "usage",
            Object::UsageHistory => "usage_history",
            Object::UploadPresets => "upload_presets",
            Object::UploadMappings => "upload_mappings",
            Object::Transformations => "transformations",
            Object::StreamingProfiles => "streaming_profiles",
            Object::Triggers => "triggers",
            Object::Tags => "tags",
            Object::AssetDerived => "asset_derived",
            Object::AssetVersions => "asset_versions",
        }
    }

    // JSON key of the row array in a list response; `None` means the whole
    // response body is a single row
    pub(crate) fn rows_key(self) -> Option<&'static str> {
        match self {
            Object::Assets => Some("resources"),
            Object::Folders => Some("folders"),
            Object::MetadataFields => Some("metadata_fields"),
            Object::Usage | Object::UsageHistory => None,
            Object::UploadPresets => Some("presets"),
            Object::UploadMappings => Some("mappings"),
            Object::Transformations => Some("transformations"),
            Object::StreamingProfiles => Some("data"),
            Object::Triggers => Some("triggers"),
            Object::Tags => Some("tags"),
            Object::AssetDerived => Some("derived"),
            Object::AssetVersions => Some("versions"),
        }
    }

    // Response key holding the cursor for the next page, also sent back as
    // the request parameter of the same name. Derived assets page inside the
    // single-asset response, which has its own `next_cursor` for something
    // else.
    pub(crate) fn cursor_key(self) -> &'static str {
        match self {
            Object::AssetDerived => "derived_next_cursor",
            _ => "next_cursor",
        }
    }

    // `tags` lists bare strings; each becomes an object with this key
    pub(crate) fn scalar_row_key(self) -> Option<&'static str> {
        match self {
            Object::Tags => Some("tag"),
            _ => None,
        }
    }

    // the only object that supports `update`, and only on these columns
    pub(crate) fn updatable_columns(self) -> &'static [&'static str] {
        match self {
            Object::Assets => &["tags", "context", "metadata"],
            _ => &[],
        }
    }

    pub(crate) fn rowid_column(self) -> Option<&'static str> {
        match self {
            Object::Assets => Some("asset_id"),
            _ => None,
        }
    }

    // column definitions for `import foreign schema`; `attrs jsonb` is
    // appended to every table
    pub(crate) fn columns(self) -> &'static str {
        match self {
            Object::Assets => {
                "asset_id text, public_id text, asset_folder text, display_name text, \
                 resource_type text, type text, format text, bytes bigint, width integer, \
                 height integer, duration double precision, secure_url text, status text, \
                 access_mode text, moderation_status text, tags jsonb, context jsonb, \
                 metadata jsonb, created_at timestamptz"
            }
            Object::Folders => "name text, path text, external_id text",
            Object::MetadataFields => "external_id text, label text, type text, mandatory boolean",
            Object::Usage => {
                "plan text, credits_used double precision, storage_bytes bigint, \
                 bandwidth_bytes bigint, transformations bigint, last_updated date"
            }
            Object::UsageHistory => {
                "date date, plan text, credits_used double precision, storage_bytes bigint, \
                 bandwidth_bytes bigint, transformations bigint, requests bigint, \
                 resources bigint, derived_resources bigint"
            }
            Object::UploadPresets => "name text, unsigned boolean, settings jsonb",
            Object::UploadMappings => "folder text, template text",
            Object::Transformations => {
                "name text, named boolean, used boolean, allowed_for_strict boolean"
            }
            Object::StreamingProfiles => "name text, display_name text, predefined boolean",
            Object::Triggers => {
                "id text, event_type text, uri_type text, uri text, auth_scheme text, \
                 created_at timestamptz, updated_at timestamptz"
            }
            Object::Tags => "tag text, resource_type text",
            Object::AssetDerived => {
                "asset_id text, id text, transformation text, format text, bytes bigint, \
                 secure_url text"
            }
            Object::AssetVersions => {
                "asset_id text, version_id text, version bigint, format text, bytes bigint, \
                 time timestamptz, restorable boolean"
            }
        }
    }

    // JSON pointer for a column whose value is not a top-level key of the
    // API object. The usage report nests most figures one level down, e.g.
    // `{"storage": {"usage": 123, "credits_usage": 0.1}}`.
    pub(crate) fn column_pointer(self, column: &str) -> Option<&'static str> {
        match (self, column) {
            (Object::Usage | Object::UsageHistory, "credits_used") => Some("/credits/usage"),
            (Object::Usage | Object::UsageHistory, "storage_bytes") => Some("/storage/usage"),
            (Object::Usage | Object::UsageHistory, "bandwidth_bytes") => Some("/bandwidth/usage"),
            (Object::Usage | Object::UsageHistory, "transformations") => {
                Some("/transformations/usage")
            }
            (Object::UsageHistory, "date") => Some("/date_requested"),
            (Object::AssetVersions, "bytes") => Some("/size"),
            _ => None,
        }
    }

    pub(crate) fn create_table_sql(self, server_name: &str) -> String {
        let name = self.name();
        let rowid = self
            .rowid_column()
            .map(|c| format!(", rowid_column '{c}'"))
            .unwrap_or_default();
        format!(
            "create foreign table if not exists {name} (\n  {},\n  attrs jsonb\n)\n\
             server {} options (object '{name}'{rowid})",
            self.columns(),
            quote_ident(server_name)
        )
    }
}

// The host passes the server name as Postgres parsed it (quotes removed), so
// always quote it, doubling any embedded `"`.
fn quote_ident(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_known_and_unknown() {
        assert_eq!(Object::parse("assets"), Ok(Object::Assets));
        assert_eq!(Object::parse("metadata_fields"), Ok(Object::MetadataFields));
        let err = Object::parse("videos").unwrap_err();
        assert!(err.contains("'videos'"));
        assert!(err.contains("assets, folders, metadata_fields, usage, usage_history"));
        assert_eq!(Object::parse("asset_versions"), Ok(Object::AssetVersions));
    }

    #[test]
    fn create_table_sql_has_rowid_only_for_assets() {
        let assets = Object::Assets.create_table_sql("cloudinary_server");
        assert!(assets.starts_with("create foreign table if not exists assets ("));
        assert!(assets.contains("attrs jsonb"));
        assert!(assets.ends_with("options (object 'assets', rowid_column 'asset_id')"));

        let usage = Object::Usage.create_table_sql("s");
        assert!(usage.ends_with("server \"s\" options (object 'usage')"));
    }

    #[test]
    fn create_table_sql_quotes_server_name() {
        let sql = Object::Usage.create_table_sql("my \"odd\" server");
        assert!(
            sql.ends_with("server \"my \"\"odd\"\" server\" options (object 'usage')"),
            "{sql}"
        );
        let sql = Object::Usage.create_table_sql("x; drop table t; --");
        assert!(
            sql.contains("server \"x; drop table t; --\" options"),
            "{sql}"
        );
    }

    #[test]
    fn usage_pointers() {
        assert_eq!(
            Object::Usage.column_pointer("storage_bytes"),
            Some("/storage/usage")
        );
        assert_eq!(Object::Usage.column_pointer("plan"), None);
        assert_eq!(Object::Assets.column_pointer("storage_bytes"), None);
        assert_eq!(
            Object::UsageHistory.column_pointer("date"),
            Some("/date_requested")
        );
        assert_eq!(Object::AssetVersions.column_pointer("bytes"), Some("/size"));
    }

    #[test]
    fn every_object_has_columns_and_a_unique_name() {
        let mut names: Vec<_> = ALL.iter().map(|o| o.name()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), ALL.len());
        for o in ALL {
            assert!(!o.columns().is_empty());
            assert!(
                !o.columns().contains("attrs"),
                "attrs is appended for {}",
                o.name()
            );
        }
    }

    #[test]
    fn derived_pages_with_its_own_cursor() {
        assert_eq!(Object::AssetDerived.cursor_key(), "derived_next_cursor");
        assert_eq!(Object::Tags.cursor_key(), "next_cursor");
    }
}
