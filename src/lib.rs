// Cloudinary Wasm foreign data wrapper for Supabase Wrappers.
//
// Pure logic (expression building, row mapping, paging, errors, options)
// lives in modules with no host imports so it can be unit-tested with a
// plain `cargo test` on the native target. The host-bound parts (bindings,
// HTTP client and the `Guest` impl) only compile for wasm32.

// items used only by the wasm32 guest are dead code in native test builds
#![cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]

mod config;
mod error;
mod expression;
mod mapping;
mod objects;
mod paging;
mod plan;

#[cfg(target_arch = "wasm32")]
#[allow(warnings)]
#[rustfmt::skip]
mod bindings;
#[cfg(target_arch = "wasm32")]
mod client;

#[cfg(target_arch = "wasm32")]
mod fdw {

    use serde_json::Value as JsonValue;

    use crate::bindings::{
        self,
        exports::supabase::wrappers::routines::Guest,
        supabase::wrappers::{
            stats, time,
            types::{
                Cell, Context, FdwError, FdwResult, ImportForeignSchemaStmt, ImportSchemaType,
                OptionsType, Row, TypeOid, Value,
            },
            utils,
        },
    };
    use crate::client::{Client, FDW_NAME};
    use crate::config::{
        self, DEFAULT_API_URL, DEFAULT_MAX_PAGES, DEFAULT_MAX_UPDATES, SecretSource,
    };
    use crate::expression::{self, QualSpec, QualValue, Scalar, SearchRequest};
    use crate::mapping::{self, ColType, Out};
    use crate::objects::{self, Object};
    use crate::paging::{self, Pager, Step};
    use crate::plan::{self, Fetch};

    // what the current scan fetches
    #[derive(Debug, Default)]
    enum Scan {
        #[default]
        None,
        // POST /resources/search
        Search {
            req: SearchRequest,
            limit: Option<(i64, i64)>,
        },
        // GET /resources/{asset_id}
        AssetById(String),
        // GET each path in turn, following its cursor
        Fetches {
            list: Vec<Fetch>,
            idx: usize,
        },
        // the quals can't be served (e.g. asset_derived without an
        // asset_id); raised on the first fetch, since a lateral subquery
        // supplies its asset_id only when the scan restarts per outer row
        Failed(String),
    }

    #[derive(Debug, Default)]
    struct CloudinaryFdw {
        client: Client,
        max_pages: u32,
        max_updates: u32,

        object: Option<Object>,
        columns: Vec<(String, ColType)>,
        scan: Scan,
        pager: Pager,
        src_rows: Vec<JsonValue>,
        src_idx: usize,
        capped_warned: bool,

        updates: u32,
    }

    static mut INSTANCE: *mut CloudinaryFdw = std::ptr::null_mut::<CloudinaryFdw>();

    impl CloudinaryFdw {
        fn init() {
            let instance = Self::default();
            unsafe {
                INSTANCE = Box::leak(Box::new(instance));
            }
        }

        fn this_mut() -> &'static mut Self {
            unsafe { &mut (*INSTANCE) }
        }

        fn table_object(ctx: &Context) -> Result<Object, FdwError> {
            let opts = ctx.get_options(&OptionsType::Table);
            Object::parse(&opts.require("object")?)
        }

        fn col_type(oid: TypeOid) -> ColType {
            match oid {
                TypeOid::Bool => ColType::Bool,
                TypeOid::I8 => ColType::I8,
                TypeOid::I16 => ColType::I16,
                TypeOid::F32 => ColType::F32,
                TypeOid::I32 => ColType::I32,
                TypeOid::F64 => ColType::F64,
                TypeOid::I64 => ColType::I64,
                TypeOid::Numeric => ColType::Numeric,
                TypeOid::String => ColType::String,
                TypeOid::Date => ColType::Date,
                TypeOid::Timestamp => ColType::Timestamp,
                TypeOid::Timestamptz => ColType::Timestamptz,
                TypeOid::Json => ColType::Json,
                TypeOid::Uuid => ColType::Other("uuid".to_owned()),
                TypeOid::Other(name) => ColType::Other(name),
            }
        }

        fn to_cell(out: Out) -> Cell {
            match out {
                Out::Bool(v) => Cell::Bool(v),
                Out::I8(v) => Cell::I8(v),
                Out::I16(v) => Cell::I16(v),
                Out::F32(v) => Cell::F32(v),
                Out::I32(v) => Cell::I32(v),
                Out::F64(v) => Cell::F64(v),
                Out::I64(v) => Cell::I64(v),
                Out::Numeric(v) => Cell::Numeric(v),
                Out::String(v) => Cell::String(v),
                Out::Date(v) => Cell::Date(v),
                Out::Timestamp(v) => Cell::Timestamp(v),
                Out::Timestamptz(v) => Cell::Timestamptz(v),
                Out::Json(v) => Cell::Json(v),
            }
        }

        fn to_scalar(cell: &Cell) -> Option<Scalar> {
            match cell {
                Cell::String(s) => Some(Scalar::Str(s.clone())),
                Cell::I8(v) => Some(Scalar::Int(*v as i64)),
                Cell::I16(v) => Some(Scalar::Int(*v as i64)),
                Cell::I32(v) => Some(Scalar::Int(*v as i64)),
                Cell::I64(v) => Some(Scalar::Int(*v)),
                Cell::F32(v) => Some(Scalar::Float(*v as f64)),
                Cell::F64(v) | Cell::Numeric(v) => Some(Scalar::Float(*v)),
                Cell::Bool(v) => Some(Scalar::Bool(*v)),
                Cell::Date(v) => Some(Scalar::Date(*v)),
                Cell::Timestamp(v) | Cell::Timestamptz(v) => Some(Scalar::Timestamp(*v)),
                _ => None,
            }
        }

        fn qual_specs(ctx: &Context) -> Vec<QualSpec> {
            ctx.get_quals()
                .iter()
                .filter_map(|q| {
                    let value = match q.value() {
                        Value::Cell(c) => QualValue::One(Self::to_scalar(&c)?),
                        Value::Array(cells) => QualValue::List(
                            cells.iter().map(Self::to_scalar).collect::<Option<_>>()?,
                        ),
                    };
                    Some(QualSpec {
                        field: q.field(),
                        operator: q.operator(),
                        value,
                        use_or: q.use_or(),
                    })
                })
                .collect()
        }

        fn plan_scan(&self, ctx: &Context, object: Object) -> Scan {
            match object {
                Object::Assets => {
                    let quals = Self::qual_specs(ctx);
                    if let Some(id) = expression::asset_id_lookup(&quals) {
                        return Scan::AssetById(id);
                    }
                    let (expr, _) = expression::build_expression(&quals);
                    if expr.is_none() {
                        utils::report_notice(
                            "cloudinary_fdw: no filter on assets could be pushed down, \
                             so this query scans every asset in the cloud",
                        );
                    }
                    let sorts: Vec<(String, bool)> = ctx
                        .get_sorts()
                        .iter()
                        .map(|s| (s.field(), s.reversed()))
                        .collect();
                    Scan::Search {
                        req: SearchRequest {
                            expression: expr,
                            sort_by: expression::build_sort_by(&sorts),
                            with_field: expression::with_fields(
                                self.columns.iter().map(|(n, _)| n.as_str()),
                            ),
                        },
                        limit: ctx.get_limit().map(|l| (l.count(), l.offset())),
                    }
                }
                _ => {
                    let today = chrono::DateTime::from_timestamp(time::epoch_secs(), 0)
                        .unwrap_or_default()
                        .date_naive();
                    match plan::fetches(object, &Self::qual_specs(ctx), today) {
                        Ok(list) => Scan::Fetches { list, idx: 0 },
                        Err(e) => Scan::Failed(format!("cloudinary_fdw: {e}")),
                    }
                }
            }
        }

        fn start_scan(&mut self, ctx: &Context) -> FdwResult {
            let object = Self::table_object(ctx)?;
            self.object = Some(object);
            self.columns = ctx
                .get_columns()
                .iter()
                .map(|c| (c.name(), Self::col_type(c.type_oid())))
                .collect();
            self.scan = self.plan_scan(ctx, object);
            self.reset_scan();
            Ok(())
        }

        fn reset_scan(&mut self) {
            self.pager.reset();
            self.src_rows.clear();
            self.src_idx = 0;
            self.capped_warned = false;
        }

        // fetch the next page into `src_rows`; returns false when the scan
        // has no more data
        fn fetch_next(&mut self) -> Result<bool, FdwError> {
            let object = self.object.ok_or("scan not started")?;

            let cursor = match self.pager.next() {
                Step::Fetch(cursor) => cursor,
                // move on to the next path of a multi-path scan
                Step::Exhausted => match &mut self.scan {
                    Scan::Fetches { list, idx } if *idx + 1 < list.len() => {
                        *idx += 1;
                        self.pager.next_stream();
                        return self.fetch_next();
                    }
                    _ => return Ok(false),
                },
                Step::Capped => {
                    if !self.capped_warned {
                        utils::report_warning(&format!(
                            "cloudinary_fdw: stopped after {} requests (server option \
                             max_pages); results are incomplete. Add filters or raise max_pages.",
                            self.pager.pages()
                        ));
                        self.capped_warned = true;
                    }
                    return Ok(false);
                }
            };

            let (rows, next_cursor) = match &self.scan {
                Scan::None => return Ok(false),
                Scan::Search { req, limit } => {
                    let size = paging::page_size(*limit, self.pager.pages() == 0);
                    let body = req.body(size, cursor.as_deref());
                    let resp = self.client.post_json("resources/search", body)?;
                    plan::rows_of(object, resp, &[])
                }
                Scan::AssetById(id) => {
                    let path = format!("resources/{}", mapping::percent_encode(id));
                    match self.client.get(&path, true)? {
                        Some(asset) => (vec![asset], None),
                        None => (vec![], None),
                    }
                }
                Scan::Fetches { list, idx } => {
                    let Some(fetch) = list.get(*idx) else {
                        return Ok(false);
                    };
                    let path = fetch.page_path(object.cursor_key(), cursor.as_deref());
                    // a per-asset listing of a missing asset is empty
                    let per_asset = matches!(object, Object::AssetDerived | Object::AssetVersions);
                    match self.client.get(&path, per_asset)? {
                        Some(resp) => plan::rows_of(object, resp, &fetch.extra),
                        None => (vec![], None),
                    }
                }
                Scan::Failed(e) => return Err(e.clone()),
            };

            stats::inc_stats(FDW_NAME, stats::Metric::RowsIn, rows.len() as i64);
            self.pager.fetched(next_cursor);
            self.src_rows = rows;
            self.src_idx = 0;
            Ok(true)
        }

        fn update_params(row: &Row) -> Result<Vec<(String, String)>, FdwError> {
            let updatable = Object::Assets.updatable_columns();
            let mut params = Vec::new();
            for (col, cell) in row.cols().iter().zip(row.cells().iter()) {
                if !updatable.contains(&col.as_str()) {
                    return Err(format!(
                        "cannot update column '{col}': only tags, context and metadata are updatable"
                    ));
                }
                let value: JsonValue = match cell {
                    Some(Cell::Json(s)) => serde_json::from_str(s).map_err(|e| e.to_string())?,
                    Some(_) => return Err(format!("column '{col}' must be jsonb")),
                    None => {
                        return Err(format!(
                            "cannot set '{col}' to null; use '[]' or '{{}}' to clear it"
                        ));
                    }
                };
                let param = match col.as_str() {
                    "tags" => mapping::tags_param(&value)?,
                    _ => mapping::pairs_param(col, &value)?,
                };
                params.push((col.clone(), param));
            }
            Ok(params)
        }
    }

    impl Guest for CloudinaryFdw {
        fn host_version_requirement() -> String {
            // 0.1.5 added `import foreign schema`
            // semver ref: https://docs.rs/semver/latest/semver/enum.Op.html
            "^0.1.5".to_string()
        }

        fn init(ctx: &Context) -> FdwResult {
            Self::init();
            let this = Self::this_mut();

            let opts = ctx.get_options(&OptionsType::Server);
            let cloud_name = opts.require("cloud_name")?;
            config::validate_cloud_name(&cloud_name)?;
            let api_url = opts.require_or("api_url", DEFAULT_API_URL);
            config::validate_api_url(&api_url, opts.get("allow_insecure_api_url").as_deref())?;
            let api_key = opts.require("api_key")?;
            let api_secret =
                match config::secret_source(opts.get("api_secret"), opts.get("api_secret_id"))? {
                    SecretSource::Plain(secret) => secret,
                    SecretSource::Vault(id) => utils::get_vault_secret(&id)
                        .ok_or_else(|| format!("Vault secret '{id}' not found (api_secret_id)"))?,
                };

            this.max_pages =
                config::positive_option("max_pages", opts.get("max_pages"), DEFAULT_MAX_PAGES)?;
            this.max_updates = config::positive_option(
                "max_updates",
                opts.get("max_updates"),
                DEFAULT_MAX_UPDATES,
            )?;
            this.pager = Pager::new(this.max_pages);
            this.client = Client::new(&api_url, &cloud_name, &api_key, &api_secret);

            stats::inc_stats(FDW_NAME, stats::Metric::CreateTimes, 1);
            Ok(())
        }

        fn begin_scan(ctx: &Context) -> FdwResult {
            Self::this_mut().start_scan(ctx)
        }

        fn iter_scan(_ctx: &Context, row: &Row) -> Result<Option<u32>, FdwError> {
            let this = Self::this_mut();

            // fetch lazily; loop since a page may be empty but have a cursor
            while this.src_idx >= this.src_rows.len() {
                if !this.fetch_next()? {
                    return Ok(None);
                }
            }

            let object = this.object.ok_or("scan not started")?;
            let src_row = &this.src_rows[this.src_idx];
            for (name, col_type) in &this.columns {
                let cell = mapping::column_value(object, src_row, name, col_type)?;
                row.push(cell.map(Self::to_cell).as_ref());
            }
            this.src_idx += 1;
            stats::inc_stats(FDW_NAME, stats::Metric::RowsOut, 1);

            Ok(Some(0))
        }

        fn re_scan(ctx: &Context) -> FdwResult {
            let this = Self::this_mut();
            // re-plan from the quals, whose values may come from the outer
            // row of a join (e.g. asset_derived joined on asset_id)
            if let Some(object) = this.object
                && object != Object::Assets
            {
                this.scan = this.plan_scan(ctx, object);
            }
            this.reset_scan();
            Ok(())
        }

        fn end_scan(_ctx: &Context) -> FdwResult {
            let this = Self::this_mut();
            this.src_rows.clear();
            this.scan = Scan::None;
            Ok(())
        }

        fn begin_modify(ctx: &Context) -> FdwResult {
            let this = Self::this_mut();
            let object = Self::table_object(ctx)?;
            if object.updatable_columns().is_empty() {
                return Err(format!(
                    "cloudinary_fdw: {} is read-only; only update on assets is supported",
                    object.name()
                ));
            }
            let opts = ctx.get_options(&OptionsType::Table);
            let rowid = opts.require("rowid_column")?;
            if Some(rowid.as_str()) != object.rowid_column() {
                return Err(format!(
                    "rowid_column must be 'asset_id' for {}, got '{rowid}'",
                    object.name()
                ));
            }
            this.object = Some(object);
            this.updates = 0;
            Ok(())
        }

        fn insert(_ctx: &Context, _row: &Row) -> FdwResult {
            Err(
                "cloudinary_fdw: insert is not supported; only update on assets is supported"
                    .to_owned(),
            )
        }

        fn update(_ctx: &Context, rowid: Cell, row: &Row) -> FdwResult {
            let this = Self::this_mut();
            let asset_id = match rowid {
                Cell::String(s) => s,
                _ => return Err("invalid rowid: asset_id must be text".to_owned()),
            };

            // rows arrive one at a time, so cap the statement as it goes
            this.updates += 1;
            if this.updates > this.max_updates {
                return Err(format!(
                    "cloudinary_fdw: update touches more than {} assets (server option \
                     max_updates); narrow the where clause or raise max_updates",
                    this.max_updates
                ));
            }

            let params = Self::update_params(row)?;
            if params.is_empty() {
                return Ok(());
            }
            let path = format!("resources/{}", mapping::percent_encode(&asset_id));
            this.client.put_form(&path, mapping::form_encode(&params))?;
            stats::inc_stats(FDW_NAME, stats::Metric::RowsOut, 1);
            Ok(())
        }

        fn delete(_ctx: &Context, _rowid: Cell) -> FdwResult {
            Err(
                "cloudinary_fdw: delete is not supported; only update on assets is supported"
                    .to_owned(),
            )
        }

        fn end_modify(_ctx: &Context) -> FdwResult {
            Ok(())
        }

        fn import_foreign_schema(
            _ctx: &Context,
            stmt: ImportForeignSchemaStmt,
        ) -> Result<Vec<String>, FdwError> {
            let listed = |o: &Object| stmt.table_list.iter().any(|t| t == o.name());
            let ret = objects::ALL
                .iter()
                .filter(|o| match stmt.list_type {
                    ImportSchemaType::All => true,
                    ImportSchemaType::LimitTo => listed(o),
                    ImportSchemaType::Except => !listed(o),
                })
                .map(|o| o.create_table_sql(&stmt.server_name))
                .collect();
            Ok(ret)
        }
    }

    bindings::export!(CloudinaryFdw with_types_in bindings);
}
