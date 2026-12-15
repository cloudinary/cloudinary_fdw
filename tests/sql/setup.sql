-- Integration test setup: run once against a fresh supabase/postgres
-- container. {{MOCK_HOST}} is replaced by the test driver.

create extension if not exists wrappers with schema extensions;
create extension if not exists supabase_vault;

drop foreign data wrapper if exists wasm_wrapper cascade;
create foreign data wrapper wasm_wrapper
  handler wasm_fdw_handler
  validator wasm_fdw_validator;

-- the main server reads its secret from Vault
do $$
declare
  key_id uuid;
begin
  delete from vault.secrets where name = 'cloudinary_test';
  key_id := vault.create_secret('test_secret', 'cloudinary_test', 'Cloudinary API secret for tests');
  execute format(
    $sql$
    create server cloudinary_server
      foreign data wrapper wasm_wrapper
      options (
        fdw_package_url 'file:///cloudinary_fdw.wasm',
        fdw_package_name 'cloudinary:cloudinary-fdw',
        fdw_package_version '0.1.0',
        api_url 'http://{{MOCK_HOST}}:8080/v1_1',
        allow_insecure_api_url 'true',
        cloud_name 'demo',
        api_key 'test_key',
        api_secret_id %L
      )
    $sql$, key_id);
end $$;

drop schema if exists cloudinary cascade;
create schema cloudinary;
import foreign schema cloudinary from server cloudinary_server into cloudinary;

-- one server (and schema) per special case; plain secrets are fine here
do $$
declare
  s record;
begin
  for s in select * from (values
    ('capped',      'demo',        'test_secret',  ', max_pages ''1'', max_updates ''1'''),
    ('badauth',     'demo',        'wrong_secret', ''),
    ('ratelimited', 'ratelimited', 'test_secret',  ''),
    ('lowlimit',    'lowlimit',    'test_secret',  ''),
    ('broken',      'broken',      'test_secret',  '')
  ) as t(name, cloud, secret, extra)
  loop
    execute format(
      $sql$
      create server %I
        foreign data wrapper wasm_wrapper
        options (
          fdw_package_url 'file:///cloudinary_fdw.wasm',
          fdw_package_name 'cloudinary:cloudinary-fdw',
          fdw_package_version '0.1.0',
          api_url 'http://{{MOCK_HOST}}:8080/v1_1',
          allow_insecure_api_url 'true',
          cloud_name %L,
          api_key 'test_key',
          api_secret %L
          %s
        )
      $sql$, 'cloudinary_' || s.name || '_server', s.cloud, s.secret, s.extra);
    execute format('drop schema if exists %I cascade', 'cloudinary_' || s.name);
    execute format('create schema %I', 'cloudinary_' || s.name);
    execute format(
      'import foreign schema cloudinary from server %I into %I',
      'cloudinary_' || s.name || '_server', 'cloudinary_' || s.name);
  end loop;
end $$;

-- a local table referencing Cloudinary images, for the orphan-asset join
drop table if exists public.products;
create table public.products (id int primary key, name text, image_id text);
insert into public.products values
  (1, 'Red shoe', 'products/shoe-red'),
  (2, 'Blue shoe', 'products/shoe-blue'),
  (3, 'Bag', 'products/bag-1');
