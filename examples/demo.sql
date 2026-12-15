-- cloudinary_fdw demo: query and tag Cloudinary assets from Postgres.
-- Replace the <...> placeholders, then run in the Supabase SQL editor.

create extension if not exists wrappers with schema extensions;

create foreign data wrapper wasm_wrapper
  handler wasm_fdw_handler
  validator wasm_fdw_validator;

-- keep the API secret in Vault, not in server options
select vault.create_secret('<API secret>', 'cloudinary', 'Cloudinary API secret for Wrappers');

create server cloudinary_server
  foreign data wrapper wasm_wrapper
  options (
    fdw_package_url 'https://github.com/cloudinary/cloudinary_fdw/releases/download/v0.1.0/cloudinary_fdw.wasm',
    fdw_package_name 'cloudinary:cloudinary-fdw',
    fdw_package_version '0.1.0',
    fdw_package_checksum '4104d92b29d6f72c1e7bd88d734acff11b6047353d5b5d3f83cdc8050b97db45',
    cloud_name '<cloud name>',
    api_key '<API key>',
    api_secret_id '<key_id returned above>'
  );

-- a private schema: never expose foreign tables through the Data API
create schema if not exists cloudinary;
revoke all on schema cloudinary from anon, authenticated;
import foreign schema cloudinary from server cloudinary_server into cloudinary;

-- 1. what's in a folder (filter pushed to the Search API)
select public_id, format, bytes, created_at
from cloudinary.assets
where asset_folder = 'products'
order by created_at desc
limit 10;

-- 2. large originals worth optimizing
select public_id, format, pg_size_pretty(bytes) as size
from cloudinary.assets
where bytes > 2000000 and format in ('jpg', 'png')
order by bytes desc;

-- 3. orphaned images: in Cloudinary but not referenced by any product
--    (assumes a products table with an image_id column holding public_ids)
select a.public_id, pg_size_pretty(a.bytes) as size
from cloudinary.assets a
left join products p on p.image_id = a.public_id
where a.asset_folder = 'products' and p.id is null;

-- 4. account usage
select plan, credits_used, pg_size_pretty(storage_bytes) as storage,
       pg_size_pretty(bandwidth_bytes) as bandwidth, transformations, last_updated
from cloudinary.usage;

-- 5. folder tree and metadata schema
select path from cloudinary.folders order by path;
select external_id, label, type, mandatory from cloudinary.metadata_fields;

-- 6. configuration audit: presets anyone can upload with, webhook targets,
--    and named transformations nobody uses
select name, settings->>'folder' as folder from cloudinary.upload_presets where unsigned;
select event_type, uri from cloudinary.triggers;
select name from cloudinary.transformations where named and not used;

-- 7. daily delivery for a week (one request per day; use literal dates)
select date, pg_size_pretty(bandwidth_bytes) as bandwidth, requests
from cloudinary.usage_history
where date between '<yyyy-mm-dd>' and '<yyyy-mm-dd + 6>'
order by date;

-- 8. derived files behind the biggest originals (one request per asset)
select a.public_id, d.files, pg_size_pretty(d.bytes) as derived_size
from cloudinary.assets a
cross join lateral (
  select count(*) as files, sum(bytes) as bytes
  from cloudinary.asset_derived d where d.asset_id = a.asset_id
) d
where a.resource_type = 'image' and a.bytes > 10000000
order by d.bytes desc nulls last;

-- 9. bulk-tag a product line (one Admin API call per asset, max 500 per statement)
update cloudinary.assets
set tags = tags || '["summer-sale"]'::jsonb
where asset_folder = 'products' and public_id like 'products/shoe%';

select public_id, tags from cloudinary.assets where tags ? 'summer-sale';
