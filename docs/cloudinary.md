---
source:
documentation:
author: cloudinary
tags:
  - wasm
  - community
---

# Cloudinary

[Cloudinary](https://cloudinary.com/) is a media platform for storing, transforming, optimizing and delivering images, videos and other files.

The Cloudinary Wrapper is a WebAssembly(Wasm) foreign data wrapper which allows you to read your Cloudinary assets, folders, structured metadata fields, tags, account usage and daily usage history, configuration (upload presets, upload mappings, transformations, streaming profiles and webhook triggers), and each asset's derived files and backed-up versions from within your Postgres database. It can also update asset tags, contextual metadata and structured metadata.

!!! warning

    Only install Wasm packages from sources you trust. A Wasm foreign data wrapper runs inside your database and receives the credentials you give it. Always set `fdw_package_checksum` so Postgres refuses a package that has been altered.

!!! warning

    Restrict access to foreign tables to trusted roles. Never create them in a schema exposed through the Supabase Data API (such as `public`): anyone with API access could then read your Cloudinary data, spend your Admin API rate limit, or change your asset tags and metadata.

## Available Versions

| Version | Wasm Package URL                                                                            | Checksum                                                           | Required Wrappers Version |
| ------- | ------------------------------------------------------------------------------------------- | ------------------------------------------------------------------ | ------------------------- |
| 0.1.0   | `https://github.com/cloudinary/cloudinary_fdw/releases/download/v0.1.0/cloudinary_fdw.wasm` | `4104d92b29d6f72c1e7bd88d734acff11b6047353d5b5d3f83cdc8050b97db45` | >=0.5.0                   |

## Preparation

Before you can query Cloudinary, you need to enable the Wrappers extension and store your credentials in Postgres.

### Enable Wrappers

Make sure the `wrappers` extension is installed on your database:

```sql
create extension if not exists wrappers with schema extensions;
```

### Enable the Cloudinary Wrapper

Enable the Wasm foreign data wrapper:

```sql
create foreign data wrapper wasm_wrapper
  handler wasm_fdw_handler
  validator wasm_fdw_validator;
```

### Store your credentials (optional)

By default, Postgres stores FDW credentials inside `pg_catalog.pg_foreign_server` in plain text. Anyone with access to this table will be able to view these credentials. Wrappers is designed to work with [Vault](https://supabase.com/docs/guides/database/vault), which provides an additional level of security for storing credentials. We recommend using Vault to store your credentials.

Your cloud name, API key and API secret are on the [API Keys page](https://console.cloudinary.com/settings/api-keys) of the Cloudinary Console. Only the API secret needs protecting.

```sql
-- Save your Cloudinary API secret in Vault and retrieve the created `key_id`
select vault.create_secret(
  '<API secret>', -- Cloudinary API secret
  'cloudinary',
  'Cloudinary API secret for Wrappers'
);
```

### Connecting to Cloudinary

We need to provide Postgres with the credentials to access Cloudinary, and any additional options. We can do this using the `create server` command:

=== "With Vault"

    ```sql
    create server cloudinary_server
      foreign data wrapper wasm_wrapper
      options (
        fdw_package_url 'https://github.com/cloudinary/cloudinary_fdw/releases/download/v0.1.0/cloudinary_fdw.wasm',
        fdw_package_name 'cloudinary:cloudinary-fdw',
        fdw_package_version '0.1.0',
        fdw_package_checksum '4104d92b29d6f72c1e7bd88d734acff11b6047353d5b5d3f83cdc8050b97db45',
        cloud_name '<cloud name>',
        api_key '<API key>',
        api_secret_id '<key_ID>' -- The Key ID from above.
      );
    ```

=== "Without Vault"

    ```sql
    create server cloudinary_server
      foreign data wrapper wasm_wrapper
      options (
        fdw_package_url 'https://github.com/cloudinary/cloudinary_fdw/releases/download/v0.1.0/cloudinary_fdw.wasm',
        fdw_package_name 'cloudinary:cloudinary-fdw',
        fdw_package_version '0.1.0',
        fdw_package_checksum '4104d92b29d6f72c1e7bd88d734acff11b6047353d5b5d3f83cdc8050b97db45',
        cloud_name '<cloud name>',
        api_key '<API key>',
        api_secret '<API secret>' -- stored in plain text in pg_foreign_server
      );
    ```

Note the `fdw_package_*` options are required, which specify the Wasm package metadata. You can get the available package version list from [above](#available-versions).

The full list of server options:

| Option                   | Required     | Description                                                                                                                              |
| ------------------------ | ------------ | ---------------------------------------------------------------------------------------------------------------------------------------- |
| `cloud_name`             | Yes          | Your cloud name: lowercase letters, digits, `_` and `-`                                                                                  |
| `api_key`                | Yes          | API key                                                                                                                                  |
| `api_secret_id`          | One of these | Vault secret id of the API secret (recommended)                                                                                          |
| `api_secret`             | One of these | API secret in plain text; visible to anyone who can read `pg_foreign_server`                                                             |
| `api_url`                | No           | API base URL, default `https://api.cloudinary.com/v1_1`. Must be `https://`, with no credentials, query string or fragment               |
| `allow_insecure_api_url` | No           | Set to `'true'` to accept an `http://` `api_url`. For local testing against a mock API only: the API key and secret are sent unencrypted |
| `max_pages`              | No           | Maximum API requests per scan, default `20`. A scan that reaches it stops with a warning and partial results                             |
| `max_updates`            | No           | Maximum assets one `update` statement may change, default `500`                                                                          |

Setting both `api_secret_id` and `api_secret`, or neither, is an error.

### Create a schema

We recommend creating a schema to hold all the foreign tables:

```sql
create schema if not exists cloudinary;
```

### Querying from the Data API

To query the tables with `supabase-js` from server-side code, add `cloudinary` to the exposed schemas in your project's API settings and grant access to the `service_role` only. Foreign tables don't support row level security, so don't grant them to `anon` or `authenticated`. Wasm wrappers record request stats as the querying role, so that role also needs access to `extensions.wrappers_fdw_stats`:

```sql
grant usage on schema cloudinary to service_role;
grant select, update on all tables in schema cloudinary to service_role;
grant select, insert, update on extensions.wrappers_fdw_stats to service_role;
```

```js
const { data } = await supabase
  .schema('cloudinary')
  .from('assets')
  .select('public_id, bytes')
  .eq('asset_folder', 'products')
  .order('bytes', { ascending: false })
  .limit(10)
```

Filters, `order` and `limit` are pushed down to Cloudinary just as they are in SQL.

PostgREST adds `returning` to every update, which Wasm wrappers don't support, so `.update()` on a foreign table fails with "RETURNING is not supported". Wrap updates in a function and call it with `.rpc()`:

```sql
create function cloudinary.tag_assets(ids text[], tag text)
returns int language plpgsql as $$
declare tagged int;
begin
  update cloudinary.assets set tags = tags || jsonb_build_array(tag)
  where public_id = any(ids) and not tags ? tag;
  get diagnostics tagged = row_count;
  return tagged;
end $$;
```

```js
const { data: tagged } = await supabase
  .schema('cloudinary')
  .rpc('tag_assets', { ids: ['products/shoe-red'], tag: 'sale' })
```

## Options

The full list of foreign table options are below:

- `object` - Object name in Cloudinary, required.

Supported objects are listed below:

| Object               | Contents                                          |
| -------------------- | ------------------------------------------------- |
| `assets`             | Images, videos and raw files                      |
| `folders`            | Asset folders at every depth                      |
| `metadata_fields`    | Structured metadata field definitions             |
| `tags`               | Tag names per resource type                       |
| `usage`              | Current usage report                              |
| `usage_history`      | Daily usage reports for the last three months     |
| `upload_presets`     | Upload presets                                    |
| `upload_mappings`    | Auto-upload mappings (folder to remote URL)       |
| `transformations`    | Named and stored transformations                  |
| `streaming_profiles` | Adaptive streaming profiles                       |
| `triggers`           | Webhook notification triggers                     |
| `asset_derived`      | Derived files of given assets                     |
| `asset_versions`     | Backed-up versions of given assets                |

- `rowid_column` - Primary key column name, optional for data scan, required for data modify. Must be `asset_id`, and only on `assets`.

## Entities

We can use SQL [import foreign schema](https://www.postgresql.org/docs/current/sql-importforeignschema.html) to import foreign table definitions from Cloudinary.

`import foreign schema` creates every table with the definitions shown below. Every table has a catch-all `attrs jsonb` column holding the full API object. The `limit to` / `except` clauses are honored.

```sql
-- create all the foreign tables
import foreign schema cloudinary from server cloudinary_server into cloudinary;

-- or, create selected tables only
import foreign schema cloudinary
   limit to ("assets", "usage")
   from server cloudinary_server into cloudinary;

-- or, create all foreign tables except selected tables
import foreign schema cloudinary
   except ("usage")
   from server cloudinary_server into cloudinary;
```

### Assets

Images, videos and raw files in your cloud. One row per asset.

Ref: [Search API](https://cloudinary.com/documentation/search_method), [Admin API: resources](https://cloudinary.com/documentation/admin_api#resources)

#### Operations

| Object | Select | Insert | Update | Delete | Truncate |
| ------ | :----: | :----: | :----: | :----: | :------: |
| Assets |   ✅    |   ❌    |   ✅    |   ❌    |    ❌     |

#### Usage

```sql
create foreign table cloudinary.assets (
  asset_id text,
  public_id text,
  asset_folder text,
  display_name text,
  resource_type text,
  type text,
  format text,
  bytes bigint,
  width integer,
  height integer,
  duration double precision,
  secure_url text,
  status text,
  access_mode text,
  moderation_status text,
  tags jsonb,
  context jsonb,
  metadata jsonb,
  created_at timestamptz,
  attrs jsonb
)
  server cloudinary_server
  options (
    object 'assets',
    rowid_column 'asset_id'
  );
```

#### Notes

- Reads use the Search API (`POST /resources/search`); `where asset_id = '<32-character id>'` uses the single-asset endpoint instead
- `tags`, `context` and `metadata` are fetched only when selected, since they cost extra in the Search API response
- `tags` is a JSON array of tag names; `context` is a flat JSON object of contextual metadata; `metadata` is a JSON object of structured metadata keyed by field `external_id`
- Only `active` assets are returned unless you filter on `status`, e.g. `where status = 'deleted'`
- `update` can change only `tags`, `context` and `metadata`, and needs `rowid_column 'asset_id'`:
    - `tags` must be a JSON array of strings and replaces the asset's tag set
    - `context` must be a flat JSON object and replaces the asset's contextual metadata
    - `metadata` must be a flat JSON object (values may be arrays of strings for multi-select fields); only the fields given are changed
    - each updated row is one Admin API call (`PUT /resources/{asset_id}`), so an update is capped at `max_updates` rows
    - setting a column to `null` is an error; use `'[]'` or `'{}'` to clear it
- `insert` and `delete` are not supported: this wrapper never uploads or deletes files

### Folders

Asset folders at every depth. One row per folder.

Ref: [Admin API: search folders](https://cloudinary.com/documentation/admin_api#search_folders)

#### Operations

| Object  | Select | Insert | Update | Delete | Truncate |
| ------- | :----: | :----: | :----: | :----: | :------: |
| Folders |   ✅    |   ❌    |   ❌    |   ❌    |    ❌     |

#### Usage

```sql
create foreign table cloudinary.folders (
  name text,
  path text,
  external_id text,
  attrs jsonb
)
  server cloudinary_server
  options (
    object 'folders'
  );
```

#### Notes

- Folders are read with the folder search endpoint, 500 per request, so a cloud with fewer than 500 folders costs one request
- No filters are pushed down

### Metadata Fields

Structured metadata field definitions. One row per field.

Ref: [Admin API: metadata fields](https://cloudinary.com/documentation/admin_api#metadata_fields)

#### Operations

| Object          | Select | Insert | Update | Delete | Truncate |
| --------------- | :----: | :----: | :----: | :----: | :------: |
| Metadata Fields |   ✅    |   ❌    |   ❌    |   ❌    |    ❌     |

#### Usage

```sql
create foreign table cloudinary.metadata_fields (
  external_id text,
  label text,
  type text,
  mandatory boolean,
  attrs jsonb
)
  server cloudinary_server
  options (
    object 'metadata_fields'
  );
```

#### Notes

- Default values, validation rules and list values (`datasource`) are in `attrs`

### Usage

Account usage report. Always exactly one row.

Ref: [Admin API: usage](https://cloudinary.com/documentation/admin_api#usage)

#### Operations

| Object | Select | Insert | Update | Delete | Truncate |
| ------ | :----: | :----: | :----: | :----: | :------: |
| Usage  |   ✅    |   ❌    |   ❌    |   ❌    |    ❌     |

#### Usage

```sql
create foreign table cloudinary.usage (
  plan text,
  credits_used double precision,
  storage_bytes bigint,
  bandwidth_bytes bigint,
  transformations bigint,
  last_updated date,
  attrs jsonb
)
  server cloudinary_server
  options (
    object 'usage'
  );
```

#### Notes

The usage report nests most figures one level down. The columns map to the response as follows:

| Column            | Response field          |
| ----------------- | ----------------------- |
| `plan`            | `plan`                  |
| `credits_used`    | `credits.usage`         |
| `storage_bytes`   | `storage.usage`         |
| `bandwidth_bytes` | `bandwidth.usage`       |
| `transformations` | `transformations.usage` |
| `last_updated`    | `last_updated`          |

- `credits_used` is null on plans without credits
- Limits, percentages, add-on usage and media limits are in `attrs`, e.g. `attrs->'credits'->>'limit'`

### Usage History

Daily usage reports, one row per day, from three months ago up to yesterday (UTC). Use it for trends that the single current `usage` report can't show.

Ref: [Admin API: usage](https://cloudinary.com/documentation/admin_api#usage)

#### Operations

| Object        | Select | Insert | Update | Delete | Truncate |
| ------------- | :----: | :----: | :----: | :----: | :------: |
| Usage History |   ✅    |   ❌    |   ❌    |   ❌    |    ❌     |

#### Usage

```sql
create foreign table cloudinary.usage_history (
  date date,
  plan text,
  credits_used double precision,
  storage_bytes bigint,
  bandwidth_bytes bigint,
  transformations bigint,
  requests bigint,
  resources bigint,
  derived_resources bigint,
  attrs jsonb
)
  server cloudinary_server
  options (
    object 'usage_history'
  );
```

#### Notes

- Each day is one request (`GET /usage?date=YYYY-MM-DD`). Filter on `date` with `=`, `in`, `<`, `<=`, `>`, `>=` or `between` so the wrapper only asks for those days
- Use literal dates, e.g. `date >= '2026-10-01'`. An expression such as `current_date - 7` isn't pushed down
- Without a date filter, the scan asks for every day in the window, newest first, and stops at `max_pages` (default 20) with a warning. Raise `max_pages` to around `100` to read the whole three months
- Days outside the window (today, or more than three months ago) aren't requested and return no rows
- `storage_bytes`, `resources` and `derived_resources` are totals on that day; `bandwidth_bytes`, `transformations` and `requests` are that day's activity. The columns use the same response fields as the `usage` table
- Daily `credits_used` can be `0` on plans that only report credits for the current month; the per-metric credits are in `attrs`, e.g. `attrs->'bandwidth'->>'credits_usage'`

### Tags

Tag names in use, one row per tag and resource type.

Ref: [Admin API: tags](https://cloudinary.com/documentation/admin_api#tags)

#### Operations

| Object | Select | Insert | Update | Delete | Truncate |
| ------ | :----: | :----: | :----: | :----: | :------: |
| Tags   |   ✅    |   ❌    |   ❌    |   ❌    |    ❌     |

#### Usage

```sql
create foreign table cloudinary.tags (
  tag text,
  resource_type text,
  attrs jsonb
)
  server cloudinary_server
  options (
    object 'tags'
  );
```

#### Notes

- Tags are listed per resource type (`image`, `video` and `raw`), 500 per request. Filter on `resource_type` to list only one or some of them
- `tag = 'x'` and `tag like 'x%'` are sent as a prefix, so Cloudinary returns only tags starting with `x`
- Listing tags is far cheaper than reading `assets.tags` for every asset

### Upload Presets

Upload presets, with their settings.

Ref: [Admin API: upload presets](https://cloudinary.com/documentation/admin_api#upload_presets)

#### Operations

| Object         | Select | Insert | Update | Delete | Truncate |
| -------------- | :----: | :----: | :----: | :----: | :------: |
| Upload Presets |   ✅    |   ❌    |   ❌    |   ❌    |    ❌     |

#### Usage

```sql
create foreign table cloudinary.upload_presets (
  name text,
  unsigned boolean,
  settings jsonb,
  attrs jsonb
)
  server cloudinary_server
  options (
    object 'upload_presets'
  );
```

#### Notes

- An `unsigned` preset lets anyone who knows its name upload to your cloud, so it's worth auditing
- `settings` holds the preset's upload parameters, e.g. `settings->>'folder'`

### Upload Mappings

Auto-upload mappings: a folder whose assets Cloudinary fetches from a remote URL prefix on first request.

Ref: [Admin API: upload mappings](https://cloudinary.com/documentation/admin_api#upload_mappings)

#### Operations

| Object          | Select | Insert | Update | Delete | Truncate |
| --------------- | :----: | :----: | :----: | :----: | :------: |
| Upload Mappings |   ✅    |   ❌    |   ❌    |   ❌    |    ❌     |

#### Usage

```sql
create foreign table cloudinary.upload_mappings (
  folder text,
  template text,
  attrs jsonb
)
  server cloudinary_server
  options (
    object 'upload_mappings'
  );
```

#### Notes

- `template` is the remote URL prefix for files in `folder`

### Transformations

Named and stored transformations.

Ref: [Admin API: transformations](https://cloudinary.com/documentation/admin_api#transformations)

#### Operations

| Object          | Select | Insert | Update | Delete | Truncate |
| --------------- | :----: | :----: | :----: | :----: | :------: |
| Transformations |   ✅    |   ❌    |   ❌    |   ❌    |    ❌     |

#### Usage

```sql
create foreign table cloudinary.transformations (
  name text,
  named boolean,
  used boolean,
  allowed_for_strict boolean,
  attrs jsonb
)
  server cloudinary_server
  options (
    object 'transformations'
  );
```

#### Notes

- `name` is the transformation string, or the name of a named transformation (`named` is true)
- `used` is false for transformations that have never been used to deliver an asset
- 500 per request

### Streaming Profiles

Adaptive bitrate streaming profiles, predefined and custom.

Ref: [Admin API: streaming profiles](https://cloudinary.com/documentation/admin_api#adaptive_streaming_profiles)

#### Operations

| Object             | Select | Insert | Update | Delete | Truncate |
| ------------------ | :----: | :----: | :----: | :----: | :------: |
| Streaming Profiles |   ✅    |   ❌    |   ❌    |   ❌    |    ❌     |

#### Usage

```sql
create foreign table cloudinary.streaming_profiles (
  name text,
  display_name text,
  predefined boolean,
  attrs jsonb
)
  server cloudinary_server
  options (
    object 'streaming_profiles'
  );
```

#### Notes

- The list doesn't include each profile's representations; fetch them with the Admin API if you need them

### Triggers

Webhook notification triggers: which events send notifications to which URLs.

Ref: [Admin API: triggers](https://cloudinary.com/documentation/admin_api#triggers)

#### Operations

| Object   | Select | Insert | Update | Delete | Truncate |
| -------- | :----: | :----: | :----: | :----: | :------: |
| Triggers |   ✅    |   ❌    |   ❌    |   ❌    |    ❌     |

#### Usage

```sql
create foreign table cloudinary.triggers (
  id text,
  event_type text,
  uri_type text,
  uri text,
  auth_scheme text,
  created_at timestamptz,
  updated_at timestamptz,
  attrs jsonb
)
  server cloudinary_server
  options (
    object 'triggers'
  );
```

### Asset Derived

Derived files of given assets: the transformed versions Cloudinary generated and stores. One row per derived file.

Ref: [Admin API: get details of a single resource](https://cloudinary.com/documentation/admin_api#get_details_of_a_single_resource_by_asset_id)

#### Operations

| Object        | Select | Insert | Update | Delete | Truncate |
| ------------- | :----: | :----: | :----: | :----: | :------: |
| Asset Derived |   ✅    |   ❌    |   ❌    |   ❌    |    ❌     |

#### Usage

```sql
create foreign table cloudinary.asset_derived (
  asset_id text,
  id text,
  transformation text,
  format text,
  bytes bigint,
  secure_url text,
  attrs jsonb
)
  server cloudinary_server
  options (
    object 'asset_derived'
  );
```

#### Notes

- A query must filter on `asset_id` (see [Per-asset tables](#per-asset-tables)). Each asset is one request per 100 derived files
- An `asset_id` that doesn't exist returns no rows

### Asset Versions

Backed-up versions of given assets. One row per version. Needs backups enabled on the cloud; otherwise the table is empty.

Ref: [Admin API: get details of a single resource](https://cloudinary.com/documentation/admin_api#get_details_of_a_single_resource_by_asset_id)

#### Operations

| Object         | Select | Insert | Update | Delete | Truncate |
| -------------- | :----: | :----: | :----: | :----: | :------: |
| Asset Versions |   ✅    |   ❌    |   ❌    |   ❌    |    ❌     |

#### Usage

```sql
create foreign table cloudinary.asset_versions (
  asset_id text,
  version_id text,
  version bigint,
  format text,
  bytes bigint,
  time timestamptz,
  restorable boolean,
  attrs jsonb
)
  server cloudinary_server
  options (
    object 'asset_versions'
  );
```

#### Notes

- A query must filter on `asset_id` (see [Per-asset tables](#per-asset-tables))
- Cloudinary counts each asset's request as 11 against the Admin API rate limit, so filter on few assets at a time
- `bytes` is the version's `size`

## Query Pushdown Support

Without pushdown every query on `assets` reads your whole cloud, page by page, and spends Admin API rate limit. This wrapper translates `where` clauses on `assets` into a [Search API expression](https://cloudinary.com/documentation/search_expressions) so Cloudinary does the filtering. Postgres still re-checks every condition, so results are always exact.

| SQL on `assets`                                                                  | Search expression sent                     |
| -------------------------------------------------------------------------------- | ------------------------------------------ |
| `public_id = 'a/b'`                                                              | `public_id="a/b"`                          |
| `asset_id = 'x'`                                                                 | single-asset request (`GET /resources/x`)  |
| `asset_folder`, `resource_type`, `type`, `format`, `moderation_status`, `status` with `=` | `field="value"`                   |
| `public_id like 'prod%'`                                                         | `public_id:prod*`                          |
| `bytes`, `width`, `height` with `<`, `<=`, `>`, `>=`, `=`                         | `bytes>2000000`                            |
| `created_at` with `<`, `<=`, `>`, `>=`, `=`                                       | `created_at>="2024-01-01T00:00:00Z"`       |
| `col in ('a', 'b')` on the `=` fields above                                      | `(field="a" OR field="b")`                 |
| `tags ? 'sale'`                                                                  | `tags="sale"`                              |
| anything else                                                                    | not pushed; Postgres filters               |

Multiple pushed conditions are combined with `AND`. A query on `assets` with nothing to push down emits a notice that it scans the whole cloud.

Where Cloudinary's matching is coarser than SQL's, the wrapper widens the request rather than risk losing rows:

- `like` patterns push only their literal prefix, up to the first `_`, `%`, `\` or character other than letters, digits, `/`, `-` and `.`; `like 'my_shoe%'` sends `public_id:my*`
- `created_at` comparisons are rounded outward to whole seconds, and `<` / `>` are sent as `<=` / `>=`
- `format` matching is case-insensitive in Cloudinary

**`order by`** on `created_at`, `public_id` and `bytes` is sent as `sort_by`. Postgres still sorts the result itself.

**`limit`** (plus any `offset`) sizes the first page: `select ... limit 3` asks Cloudinary for 3 assets, and Postgres stops reading after that one request. Later pages, fetched only if Postgres keeps reading (for example to apply a filter that wasn't pushed down, to join, or to sort), use the maximum page size of 500.

```sql
-- one request: asset_folder="products" AND bytes>2000000, max_results 3
select public_id, bytes
from cloudinary.assets
where asset_folder = 'products' and bytes > 2000000
limit 3;
```

### Other tables

| Table                               | Pushed down                                                                               |
| ----------------------------------- | ----------------------------------------------------------------------------------------- |
| `usage_history`                     | `date` with `=`, `in`, `<`, `<=`, `>`, `>=`, `between`: only those days are requested     |
| `tags`                              | `resource_type` with `=` or `in`; `tag = 'x'` and `tag like 'x%'` as a prefix             |
| `asset_derived`, `asset_versions`   | `asset_id` with `=` or `in` (required)                                                    |
| all others                          | nothing; each is one small listing that Postgres filters                                  |

### Per-asset tables

`asset_derived` and `asset_versions` read one asset per request, so they need the asset IDs up front. A plain join (`join cloudinary.asset_derived d on d.asset_id = a.asset_id`) fails with an error, because Wrappers can't pass the join's `asset_id` down to the foreign scan. Use one of these instead:

```sql
-- a literal id or list
select * from cloudinary.asset_derived where asset_id in ('<id 1>', '<id 2>');

-- a lateral subquery: one request per outer asset (offset 0 keeps it from becoming a plain join)
select a.public_id, d.transformation, d.bytes
from cloudinary.assets a
cross join lateral (
  select * from cloudinary.asset_derived d where d.asset_id = a.asset_id offset 0
) d
where a.asset_folder = 'products';

-- a scalar subquery per asset
select public_id,
       (select sum(bytes) from cloudinary.asset_derived d where d.asset_id = a.asset_id) as derived_bytes
from cloudinary.assets a
where a.asset_folder = 'products';
```

Keep the outer query small: each outer asset costs at least one request, and the per-asset scan's `max_pages` applies to each asset separately.

Use `explain` to see which conditions the wrapper received:

```sql
explain select * from cloudinary.assets where asset_folder = 'products';
```

## Supported Data Types

| Postgres Data Type | Cloudinary Data Type                                 |
| ------------------ | ---------------------------------------------------- |
| boolean            | Boolean                                              |
| smallint           | Number                                               |
| integer            | Number                                               |
| bigint             | Number                                               |
| real               | Number                                               |
| double precision   | Number                                               |
| numeric            | Number                                               |
| text               | String (other values are rendered as JSON text)      |
| date               | String, `YYYY-MM-DD` or ISO 8601                     |
| timestamp          | String, ISO 8601                                     |
| timestamptz        | String, ISO 8601                                     |
| jsonb              | Any, including arrays and objects                    |

A column is filled from the API field with the same name; a missing or null field is `null`. A column whose type doesn't match the data (for example `public_id integer`), or of any other type, raises an error naming the column.

## Limitations

This section describes important limitations and considerations when using this FDW:

- Every scan and update spends your [Admin API rate limit](https://cloudinary.com/documentation/admin_api#usage_limits), which is hourly and set by your plan. The wrapper emits a notice when fewer than 10% of requests remain, and fails on HTTP 420 with the reset time; it never retries
- A scan makes at most `max_pages` requests (default 20, up to 500 rows each). A scan that hits the cap returns partial results with a warning naming the option. An unfiltered `usage_history` scan needs one request per day, so it hits the default cap
- `asset_derived` and `asset_versions` need an `asset_id` filter or a lateral subquery; a plain join on `asset_id` is an error (see [Per-asset tables](#per-asset-tables))
- Filters that aren't pushed down (see [Query Pushdown Support](#query-pushdown-support)) read every matching page; add a pushable filter such as `asset_folder` to large queries
- `order by` with `limit` still reads every matching asset, because Postgres sorts the rows itself
- Cloudinary's search index lags a few seconds behind writes, so a `select` straight after an `update` may still show the old values; a query by exact `asset_id` reads the asset directly and is always current
- `asset_id` filters fall back to the Search API unless they are an exact 32-character asset id; in legacy fixed folder mode, Search API `asset_id` filters are unsupported, and `asset_folder` shows the asset's `folder`
- Uploading, deleting and transforming assets is not supported
- This wrapper queries Cloudinary over HTTP on demand. Don't put a live FDW query on a latency-critical path; use it for reporting, audits and bulk tagging
- Materialized views using these foreign tables may fail during logical backups

## Examples

### Basic Example

This example will create a "foreign table" inside your Postgres database and query its data.

```sql
create foreign table cloudinary.assets (
  asset_id text,
  public_id text,
  asset_folder text,
  format text,
  bytes bigint,
  created_at timestamptz,
  attrs jsonb
)
  server cloudinary_server
  options (
    object 'assets',
    rowid_column 'asset_id'
  );

select public_id, format, bytes
from cloudinary.assets
where asset_folder = 'products'
order by created_at desc
limit 10;
```

`attrs` is a special column which stores all the object attributes in JSON format, you can extract any attributes needed from it. See more examples below.

### Query JSON Attributes

```sql
-- image dimensions and version from the raw search result
select public_id, attrs->>'aspect_ratio' as aspect_ratio, attrs->>'version' as version
from cloudinary.assets
where resource_type = 'image' and asset_folder = 'products';

-- credit limit and percentage used
select plan, credits_used, attrs->'credits'->>'limit' as credit_limit,
       attrs->'credits'->>'used_percent' as used_percent
from cloudinary.usage;
```

### Audit and Reporting

Assumes the foreign tables were created via `import foreign schema` (see [Entities](#entities)).

```sql
-- assets not referenced by your products table
select a.public_id, a.bytes
from cloudinary.assets a
left join products p on p.image_id = a.public_id
where a.asset_folder = 'products' and p.id is null;

-- large images, biggest first
select public_id, format, bytes
from cloudinary.assets
where resource_type = 'image' and bytes > 5000000 and format in ('png', 'tiff')
order by bytes desc;

-- assets uploaded this month that are still awaiting moderation
select public_id, created_at
from cloudinary.assets
where moderation_status = 'pending' and created_at >= date_trunc('month', now());

-- storage by folder
select asset_folder, count(*) as assets, pg_size_pretty(sum(bytes)) as size
from cloudinary.assets
where resource_type = 'image'
group by asset_folder
order by sum(bytes) desc;
```

### Configuration Audit

```sql
-- presets anyone can upload with
select name, settings->>'folder' as folder
from cloudinary.upload_presets
where unsigned;

-- where webhooks send notifications
select event_type, uri, created_at from cloudinary.triggers;

-- named transformations never used for delivery
select name from cloudinary.transformations where named and not used;

-- folders filled from remote URLs on first request
select folder, template from cloudinary.upload_mappings;

-- near-duplicate tags, e.g. 'Summer' and 'summer'
select lower(tag), array_agg(tag)
from cloudinary.tags
where resource_type = 'image'
group by lower(tag)
having count(*) > 1;
```

### Usage Trends

```sql
-- daily delivery activity for October
select date, pg_size_pretty(bandwidth_bytes) as bandwidth, requests, transformations
from cloudinary.usage_history
where date between '2026-10-01' and '2026-10-31'
order by date;
```

### Derived Storage

```sql
-- the largest images and the storage their derived files take
select a.public_id, d.files, pg_size_pretty(d.bytes) as derived_size
from cloudinary.assets a
cross join lateral (
  select count(*) as files, sum(bytes) as bytes
  from cloudinary.asset_derived d
  where d.asset_id = a.asset_id
) d
where a.resource_type = 'image' and a.bytes > 10000000
order by d.bytes desc nulls last;
```

### Data Modify Example

This example will modify data in a "foreign table" inside your Postgres database, note that `rowid_column` option is mandatory for data modify:

```sql
-- replace the tag set of every summer shoe
update cloudinary.assets
set tags = '["sale", "summer"]'::jsonb
where asset_folder = 'products' and public_id like 'products/shoe%';

-- add a tag, keeping existing ones
update cloudinary.assets
set tags = tags || '["featured"]'::jsonb
where asset_id = '1931331b5242d730d08aa480cd1063ae';

-- set alt text and a structured metadata field
update cloudinary.assets
set context = '{"alt": "Red running shoe"}',
    metadata = '{"sku": "SKU-1"}'
where public_id = 'products/shoe-red';
```
