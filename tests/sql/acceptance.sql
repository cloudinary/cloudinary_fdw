-- Acceptance queries from the spec, plus the configuration and per-asset
-- tables, run against the mock API. Usage history is left out: its dates
-- depend on the day the test runs.
-- Expected output: acceptance.out (regenerate with UPDATE_EXPECTED=1).
\set VERBOSITY terse
drop schema if exists acceptance cascade;
create schema acceptance;
import foreign schema cloudinary from server cloudinary_server into acceptance;
select count(*) from acceptance.assets where asset_folder = 'products';
select public_id from acceptance.assets where public_id like 'products/shoe%' order by created_at desc limit 3;
select public_id from acceptance.assets where bytes > 2000000 and format in ('jpg', 'png') order by public_id;
select a.public_id from acceptance.assets a left join products p on p.image_id = a.public_id where p.id is null order by a.public_id;
select plan, credits_used, storage_bytes, bandwidth_bytes, transformations, last_updated from acceptance.usage;
update acceptance.assets set tags = '["sale"]'::jsonb where asset_id = '1931331b5242d730d08aa480cd1063ae';
select public_id, tags from acceptance.assets where asset_id = '1931331b5242d730d08aa480cd1063ae';
insert into acceptance.assets (public_id) values ('x'); -- must error
select name, settings->>'folder' as folder from acceptance.upload_presets where unsigned order by name;
select name from acceptance.transformations where named and not used;
select resource_type, tag from acceptance.tags where tag like 'sale%' order by 1, 2;
select a.public_id, d.transformation, d.bytes from acceptance.assets a cross join lateral (select * from acceptance.asset_derived d where d.asset_id = a.asset_id offset 0) d where a.public_id = 'products/shoe-red' order by d.bytes desc;
select * from acceptance.asset_versions; -- must error: needs an asset_id
drop schema acceptance cascade;
