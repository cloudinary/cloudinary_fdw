-- Live smoke test; run via run_smoke.sh, which sets the psql variables.
-- The API key and secret come from the environment (psql 15+), not from -v,
-- so they never appear on the psql command line.
\set QUIET on
\set ECHO none
\getenv api_key CLOUDINARY_API_KEY
\getenv api_secret CLOUDINARY_API_SECRET

create extension if not exists wrappers with schema extensions;
create extension if not exists supabase_vault;

drop schema if exists cloudinary_smoke cascade;
drop server if exists cloudinary_smoke_server cascade;
delete from vault.secrets where name = 'cloudinary_smoke';

select exists (select 1 from pg_foreign_data_wrapper where fdwname = 'wasm_wrapper') as has_wasm_wrapper \gset
\if :has_wasm_wrapper
\else
  create foreign data wrapper wasm_wrapper handler wasm_fdw_handler validator wasm_fdw_validator;
\endif

select vault.create_secret(:'api_secret', 'cloudinary_smoke', 'cloudinary_fdw smoke test') as key_id \gset

create server cloudinary_smoke_server
  foreign data wrapper wasm_wrapper
  options (
    fdw_package_url :'package_url',
    fdw_package_name 'cloudinary:cloudinary-fdw',
    fdw_package_version :'package_version',
    fdw_package_checksum :'package_checksum',
    cloud_name :'cloud_name',
    api_key :'api_key',
    api_secret_id :'key_id'
  );

create schema cloudinary_smoke;
import foreign schema cloudinary from server cloudinary_smoke_server into cloudinary_smoke;

create temp table smoke_vars as select :'smoke_folder'::text as folder, :'smoke_count'::int as n;

do $$
declare
  v smoke_vars;
  n int;
  tag_before jsonb;
  id text;
begin
  select * into v from smoke_vars;

  select count(*) into n from cloudinary_smoke.usage;
  assert n = 1, format('usage: expected 1 row, got %s', n);

  select count(*) into n from cloudinary_smoke.assets where asset_folder = v.folder;
  assert n = v.n, format('assets in %s: expected %s, got %s', v.folder, v.n, n);

  select count(*) into n from (select 1 from cloudinary_smoke.assets where asset_folder = v.folder limit 1) t;
  assert n = 1, 'limit 1 returned no rows';

  select count(*) into n from cloudinary_smoke.folders where path = v.folder;
  assert n = 1, format('folder %s not found', v.folder);

  perform * from cloudinary_smoke.metadata_fields;

  -- the configuration listings only need to answer; their contents vary by cloud
  perform * from cloudinary_smoke.upload_presets;
  perform * from cloudinary_smoke.upload_mappings;
  perform * from cloudinary_smoke.transformations;
  perform * from cloudinary_smoke.streaming_profiles;
  perform * from cloudinary_smoke.triggers;
  perform * from cloudinary_smoke.tags where resource_type = 'image';

  -- current_date - 1 isn't pushed down, so name the day as a literal
  execute format('select count(*) from cloudinary_smoke.usage_history where date = %L',
    current_date - 1) into n;
  assert n = 1, format('usage_history for yesterday: expected 1 row, got %s', n);

  -- single-asset lookup and a reversible tag update
  select asset_id, tags into id, tag_before
    from cloudinary_smoke.assets where asset_folder = v.folder order by public_id limit 1;
  select count(*) into n from cloudinary_smoke.assets where asset_id = id;
  assert n = 1, 'asset_id lookup failed';
  perform * from cloudinary_smoke.asset_derived where asset_id = id;
  perform * from cloudinary_smoke.asset_versions where asset_id = id;

  update cloudinary_smoke.assets set tags = coalesce(tag_before, '[]') || '["fdw-smoke-test"]'
    where asset_id = id;
  select count(*) into n from cloudinary_smoke.assets where asset_id = id and tags ? 'fdw-smoke-test';
  assert n = 1, 'tag update not visible';
  update cloudinary_smoke.assets set tags = coalesce(tag_before, '[]') where asset_id = id;

  raise notice 'cloudinary_fdw smoke test: all checks passed';
end $$;

drop schema cloudinary_smoke cascade;
drop server cloudinary_smoke_server cascade;
delete from vault.secrets where name = 'cloudinary_smoke';
