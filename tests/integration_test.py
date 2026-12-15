"""Integration tests: cloudinary_fdw in Supabase Postgres against the mock API.

Expects the containers started by tests/run_integration.sh:
  - Postgres (supabase/postgres image) as $DB_CONTAINER with the .wasm at /
  - the mock API reachable from Postgres as http://$MOCK_HOST:8080 and from
    here as $MOCK_URL

Each test resets the mock, runs SQL through psql, and asserts both the rows
returned and the exact requests the wrapper sent. Stdlib only.
"""

import base64
import json
import os
import subprocess
import sys
import traceback
import urllib.request
from datetime import datetime, timedelta, timezone
from pathlib import Path

DB = os.environ.get("DB_CONTAINER", "cldfdw-db")
MOCK_URL = os.environ.get("MOCK_URL", "http://localhost:18080")
MOCK_HOST = os.environ.get("MOCK_HOST", "cldfdw-mock")
SQL_DIR = Path(__file__).parent / "sql"

SECRET = "test_secret"
TOKEN = base64.b64encode(b"test_key:test_secret").decode()
SHOE_RED_ID = "1931331b5242d730d08aa480cd1063ae"
SHOE_BLUE_ID = "1ed12a6c0f5c09c77e9b8b7bc162f802"

ALL_OUTPUT = []


def psql(sql, check=True):
    """Run SQL; return (stdout rows as lists, stderr text)."""
    proc = subprocess.run(
        ["docker", "exec", "-i", DB, "psql", "-X", "-q", "-A", "-t", "-F", "\t",
         "-U", "supabase_admin", "-d", "postgres", "-v", "ON_ERROR_STOP=1"],
        input=sql, capture_output=True, text=True,
    )
    ALL_OUTPUT.append(proc.stdout + proc.stderr)
    if check and proc.returncode != 0:
        raise AssertionError(f"psql failed:\n{proc.stderr}")
    rows = [line.split("\t") for line in proc.stdout.splitlines() if line]
    return rows, proc.stderr


def psql_error(sql):
    proc = subprocess.run(
        ["docker", "exec", "-i", DB, "psql", "-X", "-q", "-A", "-t",
         "-U", "supabase_admin", "-d", "postgres", "-v", "ON_ERROR_STOP=1"],
        input=sql, capture_output=True, text=True,
    )
    ALL_OUTPUT.append(proc.stdout + proc.stderr)
    assert proc.returncode != 0, f"expected an error, got:\n{proc.stdout}"
    return proc.stderr


def mock(path, method="GET"):
    req = urllib.request.Request(MOCK_URL + path, method=method)
    with urllib.request.urlopen(req) as resp:
        return json.loads(resp.read())


def reset():
    mock("/__reset", "POST")


def requests():
    return mock("/__requests")


def paths_and_queries():
    return [(r["path"], r["query"]) for r in requests()]


def days_ago(n):
    return (datetime.now(timezone.utc).date() - timedelta(days=n)).isoformat()


def search_bodies():
    return [json.loads(r["body"]) for r in requests() if r["path"].endswith("/resources/search")]


def col(rows, i=0):
    return [r[i] for r in rows]


# --------------------------------------------------------------------------
# setup
# --------------------------------------------------------------------------


def setup():
    sql = (SQL_DIR / "setup.sql").read_text().replace("{{MOCK_HOST}}", MOCK_HOST)
    psql(sql)


# --------------------------------------------------------------------------
# select + pushdown
# --------------------------------------------------------------------------


def test_folder_equality_pushdown():
    rows, _ = psql("select count(*) from cloudinary.assets where asset_folder = 'products';")
    assert rows == [["7"]], rows
    assert search_bodies() == [{"expression": 'asset_folder="products"', "max_results": 500}]


def test_like_order_limit():
    rows, _ = psql(
        "select public_id from cloudinary.assets where public_id like 'products/shoe%' "
        "order by created_at desc limit 3;"
    )
    assert col(rows) == ["products/shoe-white", "products/shoe-black", "products/shoe-green"]
    first = search_bodies()[0]
    assert first == {
        "expression": "public_id:products/shoe*",
        "sort_by": [{"created_at": "desc"}],
        "max_results": 3,
    }, first


def test_limit_without_order_is_one_request():
    rows, _ = psql("select public_id from cloudinary.assets where public_id like 'products/%' limit 3;")
    assert len(rows) == 3
    assert len(requests()) == 1, requests()
    assert search_bodies()[0]["max_results"] == 3


def test_limit_with_offset_sizes_first_page():
    rows, _ = psql("select public_id from cloudinary.assets limit 2 offset 3;")
    assert len(rows) == 2
    assert search_bodies()[0]["max_results"] == 5


def test_numeric_and_in_pushdown():
    rows, _ = psql(
        "select public_id from cloudinary.assets where bytes > 2000000 and format in ('jpg', 'png') "
        "order by public_id;"
    )
    assert col(rows) == [
        "marketing/banner", "orphan-image", "products/bag-1",
        "products/shoe-blue", "products/shoe-red", "products/shoe-white",
    ], rows
    expr = search_bodies()[0]["expression"]
    assert expr == 'bytes>2000000 AND (format="jpg" OR format="png")', expr


def test_created_at_range_pushdown():
    rows, _ = psql(
        "select public_id from cloudinary.assets "
        "where created_at >= '2024-03-01' and created_at < '2024-03-10' order by created_at;"
    )
    assert col(rows) == ["products/shoe-red", "products/shoe-blue"], rows
    expr = search_bodies()[0]["expression"]
    assert expr == 'created_at>="2024-03-01T00:00:00Z" AND created_at<="2024-03-10T00:00:00Z"', expr


def test_tags_contains_pushdown():
    rows, _ = psql("select public_id from cloudinary.assets where tags ? 'sale' order by public_id;")
    assert col(rows) == ["products/shoe-blue", "products/shoe-red"], rows
    body = search_bodies()[0]
    assert body.get("expression") == 'tags="sale"', body
    assert body.get("with_field") == ["tags"], body


def test_unpushable_quals_filtered_by_postgres():
    rows, err = psql("select public_id from cloudinary.assets where display_name = 'bag-2';")
    assert col(rows) == ["products/bag-2"]
    assert "expression" not in search_bodies()[0]
    assert "scans every asset" in err, err


def test_with_field_only_when_selected():
    psql("select public_id from cloudinary.assets where asset_folder = 'docs';")
    assert "with_field" not in search_bodies()[0]
    reset()
    rows, _ = psql(
        "select tags, context, metadata from cloudinary.assets where public_id = 'products/shoe-red';"
    )
    assert rows == [['["sale"]', '{"alt": "Red shoe"}', '{"sku": "SKU-1"}']], rows
    assert sorted(search_bodies()[0]["with_field"]) == ["context", "metadata", "tags"]


def test_single_asset_id_is_one_request():
    rows, _ = psql(
        f"select public_id, context from cloudinary.assets where asset_id = '{SHOE_RED_ID}';"
    )
    assert rows == [["products/shoe-red", '{"alt": "Red shoe"}']], rows
    reqs = requests()
    assert [(r["method"], r["path"]) for r in reqs] == [
        ("GET", f"/v1_1/demo/resources/{SHOE_RED_ID}")
    ], reqs


def test_missing_asset_id_is_zero_rows():
    rows, _ = psql("select public_id from cloudinary.assets where asset_id = '00000000000000000000000000000000';")
    assert rows == []
    assert len(requests()) == 1


def test_lazy_paging_follows_cursor():
    # limit 1 sizes the first page to 1 row; the local filter rejects it, so
    # Postgres keeps pulling and the wrapper follows next_cursor
    rows, _ = psql("select public_id from cloudinary.assets where display_name = 'bag-2' limit 1;")
    assert col(rows) == ["products/bag-2"]
    bodies = search_bodies()
    assert [b["max_results"] for b in bodies] == [1, 500], bodies
    assert bodies[1]["next_cursor"] == "1"


def test_max_pages_stops_with_warning():
    rows, err = psql("select public_id from cloudinary_capped.assets where display_name = 'bag-2' limit 1;")
    assert rows == []
    assert len(requests()) == 1
    assert "max_pages" in err and "WARNING" in err, err


def test_rescan_restarts_from_first_page():
    # the foreign scan sits on the inner side of a nested loop, so it is
    # re-scanned per outer row
    rows, _ = psql(
        "set enable_hashjoin = off; set enable_mergejoin = off; set enable_material = off;\n"
        "select v.n, count(a.public_id) from (values (1), (2)) v(n) "
        "cross join cloudinary.assets a where a.asset_folder = 'docs' group by v.n order by v.n;"
    )
    assert rows == [["1", "1"], ["2", "1"]], rows
    assert all("next_cursor" not in b for b in search_bodies())


def test_explain_shows_quals():
    rows, _ = psql(
        "explain (verbose) select public_id from cloudinary.assets "
        "where asset_folder = 'products' and bytes > 1000;"
    )
    text = "\n".join("\t".join(r) for r in rows)
    assert "asset_folder" in text and "bytes" in text, text
    assert requests() == []


def test_folders_all_depths_in_one_request():
    rows, _ = psql("select path, name from cloudinary.folders order by path;")
    assert rows == [
        ["docs", "docs"], ["marketing", "marketing"], ["products", "products"],
        ["products/shoes", "shoes"], ["products/shoes/sale", "sale"],
    ], rows
    reqs = requests()
    assert [r["path"] for r in reqs] == ["/v1_1/demo/folders/search"], reqs
    assert reqs[0]["query"] == {"max_results": "500"}, reqs


def test_metadata_fields():
    rows, _ = psql(
        "select external_id, label, type, mandatory from cloudinary.metadata_fields order by external_id;"
    )
    assert rows == [["colors", "Colors", "set", "t"], ["sku", "SKU", "string", "f"]], rows


def test_usage():
    rows, _ = psql(
        "select plan, credits_used, storage_bytes, bandwidth_bytes, transformations, last_updated "
        "from cloudinary.usage;"
    )
    assert rows == [["Plus", "27.07", "5368709120", "7340032000", "15234", "2024-03-20"]], rows


# --------------------------------------------------------------------------
# configuration tables
# --------------------------------------------------------------------------


def test_upload_presets_follow_cursor():
    rows, _ = psql(
        "select name, unsigned, settings->>'folder' from cloudinary.upload_presets order by name;"
    )
    assert rows == [
        ["Default", "t", ""], ["private_docs", "f", "docs"],
        ["products_signed", "f", "products"], ["ugc", "t", "ugc"],
    ], rows
    # the mock pages by 3, so the 4th preset needs a second request
    assert paths_and_queries() == [
        ("/v1_1/demo/upload_presets", {"max_results": "500"}),
        ("/v1_1/demo/upload_presets", {"max_results": "500", "next_cursor": "3"}),
    ], requests()


def test_unsigned_presets_audit():
    rows, _ = psql("select name from cloudinary.upload_presets where unsigned order by name;")
    assert col(rows) == ["Default", "ugc"], rows


def test_upload_mappings():
    rows, _ = psql("select folder, template from cloudinary.upload_mappings order by folder;")
    assert rows == [
        ["supabase-avatars", "https://abcdefghijklmnop.supabase.co/storage/v1/object/public/avatars/"],
        ["wiki", "https://upload.wikimedia.org/wikipedia/"],
    ], rows


def test_unused_named_transformations():
    rows, _ = psql("select name from cloudinary.transformations where named and not used;")
    assert rows == [["t_hero"]], rows
    assert len(requests()) == 2, requests()


def test_streaming_profiles():
    rows, _ = psql(
        "select name, display_name, predefined from cloudinary.streaming_profiles order by name;"
    )
    assert rows == [["auto", "Auto", "t"], ["custom_hd", "Custom HD", "f"]], rows


def test_triggers():
    rows, _ = psql(
        "select event_type, uri_type, uri, created_at at time zone 'UTC' from cloudinary.triggers;"
    )
    assert rows == [["upload", "webhook", "https://hooks.example.com/cloudinary", "2024-02-01 09:30:00"]], rows


def test_tags_every_resource_type():
    rows, _ = psql("select resource_type, tag from cloudinary.tags order by 1, 2;")
    assert rows == [
        ["image", "sale"], ["image", "sale-2026"], ["image", "shoes"], ["image", "summer"],
        ["video", "promo"], ["video", "sale"],
    ], rows
    assert [p for p, _ in paths_and_queries()] == [
        "/v1_1/demo/tags/image", "/v1_1/demo/tags/image", "/v1_1/demo/tags/video", "/v1_1/demo/tags/raw",
    ], requests()


def test_tags_prefix_and_type_pushdown():
    rows, _ = psql(
        "select tag from cloudinary.tags where resource_type = 'image' and tag like 'sale%' order by 1;"
    )
    assert col(rows) == ["sale", "sale-2026"], rows
    assert paths_and_queries() == [
        ("/v1_1/demo/tags/image", {"max_results": "500", "prefix": "sale"}),
    ], requests()


# --------------------------------------------------------------------------
# usage history
# --------------------------------------------------------------------------


def test_usage_history_range():
    first, last = days_ago(3), days_ago(1)
    rows, _ = psql(
        "select date, requests, bandwidth_bytes, storage_bytes from cloudinary.usage_history "
        f"where date between '{first}' and '{last}' order by date;"
    )
    assert col(rows) == [days_ago(3), days_ago(2), days_ago(1)], rows
    for date, reqs, bandwidth, storage in rows:
        day = int(date[-2:])
        assert (reqs, bandwidth, storage) == (str(day), str(day * 1000), "5368709120"), rows
    # newest first, one request per day
    assert paths_and_queries() == [
        ("/v1_1/demo/usage", {"date": days_ago(1)}),
        ("/v1_1/demo/usage", {"date": days_ago(2)}),
        ("/v1_1/demo/usage", {"date": days_ago(3)}),
    ], requests()


def test_usage_history_in_list_and_outside_window():
    rows, _ = psql(
        "select date from cloudinary.usage_history "
        f"where date in ('{days_ago(5)}', '{days_ago(0)}', '2001-01-01') order by date;"
    )
    # today and dates before the 3-month window aren't requested
    assert col(rows) == [days_ago(5)], rows
    assert paths_and_queries() == [("/v1_1/demo/usage", {"date": days_ago(5)})], requests()


def test_usage_history_unfiltered_is_capped():
    rows, err = psql("select date from cloudinary_capped.usage_history;")
    assert col(rows) == [days_ago(1)], rows
    assert "stopped after 1 requests" in err, err


# --------------------------------------------------------------------------
# per-asset tables
# --------------------------------------------------------------------------


def test_asset_derived_follows_derived_cursor():
    rows, _ = psql(
        "select id, transformation, format, bytes from cloudinary.asset_derived "
        f"where asset_id = '{SHOE_RED_ID}' order by id;"
    )
    assert rows == [
        ["d1a", "c_fill,h_200,w_200/", "jpg", "15200"],
        ["d1b", "w_1200,f_auto,q_auto/", "webp", "182000"],
        ["d1c", "t_thumb/", "jpg", "9100"],
        ["d1d", "e_grayscale/", "png", "640000"],
    ], rows
    assert paths_and_queries() == [
        (f"/v1_1/demo/resources/{SHOE_RED_ID}", {"max_results": "100"}),
        (f"/v1_1/demo/resources/{SHOE_RED_ID}", {"max_results": "100", "derived_next_cursor": "3"}),
    ], requests()


def test_asset_derived_in_list():
    rows, _ = psql(
        "select asset_id, count(*), sum(bytes) from cloudinary.asset_derived "
        f"where asset_id in ('{SHOE_RED_ID}', '{SHOE_BLUE_ID}') group by 1 order by 1;"
    )
    assert rows == [[SHOE_RED_ID, "4", "846300"], [SHOE_BLUE_ID, "1", "21000"]], rows


def test_asset_derived_lateral_per_asset():
    rows, _ = psql(
        "select a.public_id, d.id from cloudinary.assets a "
        "cross join lateral (select * from cloudinary.asset_derived d "
        "where d.asset_id = a.asset_id offset 0) d "
        "where a.public_id in ('products/shoe-red', 'products/shoe-blue') order by 1, 2;"
    )
    assert rows == [
        ["products/shoe-blue", "d2a"], ["products/shoe-red", "d1a"], ["products/shoe-red", "d1b"],
        ["products/shoe-red", "d1c"], ["products/shoe-red", "d1d"],
    ], rows
    # one listing per outer asset; shoe-red's 4 derived assets take 2 pages
    gets = sorted(p for p, _ in paths_and_queries() if not p.endswith("/search"))
    assert gets == sorted([
        f"/v1_1/demo/resources/{SHOE_RED_ID}", f"/v1_1/demo/resources/{SHOE_RED_ID}",
        f"/v1_1/demo/resources/{SHOE_BLUE_ID}",
    ]), gets


def test_asset_derived_scalar_subquery():
    rows, _ = psql(
        "select public_id, (select sum(bytes) from cloudinary.asset_derived d "
        "where d.asset_id = a.asset_id) from cloudinary.assets a "
        "where a.public_id in ('products/shoe-red', 'products/shoe-green') order by 1;"
    )
    assert rows == [["products/shoe-green", ""], ["products/shoe-red", "846300"]], rows


def test_asset_derived_plain_join_explains_lateral():
    err = psql_error(
        "select a.public_id, d.id from cloudinary.assets a "
        "join cloudinary.asset_derived d on d.asset_id = a.asset_id "
        "where a.public_id = 'products/shoe-red';"
    )
    assert "lateral subquery" in err, err


def test_asset_derived_needs_asset_id():
    err = psql_error("select * from cloudinary.asset_derived;")
    assert "asset_derived needs an asset_id filter" in err, err
    assert requests() == []


def test_asset_derived_missing_asset_is_empty():
    rows, _ = psql("select * from cloudinary.asset_derived where asset_id = 'ffffffffffffffffffffffffffffffff';")
    assert rows == [], rows


def test_asset_versions():
    rows, _ = psql(
        "select version_id, version, format, bytes, time at time zone 'UTC', restorable "
        f"from cloudinary.asset_versions where asset_id = '{SHOE_RED_ID}' order by version;"
    )
    assert rows == [
        ["8b6f3e2a1c0d", "1700000000", "jpg", "2400000", "2023-11-14 22:13:20", "t"],
        ["9c7a4f3b2d1e", "1710000000", "jpg", "2500000", "2024-03-09 16:00:00", "t"],
    ], rows
    assert paths_and_queries() == [
        (f"/v1_1/demo/resources/{SHOE_RED_ID}", {"versions": "true"}),
    ], requests()


def test_new_tables_are_read_only():
    err = psql_error(
        "create foreign table cloudinary.presets_rw (name text, unsigned boolean) "
        "server cloudinary_server options (object 'upload_presets', rowid_column 'name');\n"
        "update cloudinary.presets_rw set unsigned = false;"
    )
    assert "upload_presets is read-only" in err, err


def test_type_mismatch_names_column():
    err = psql_error(
        "create foreign table cloudinary.bad_assets (public_id integer) "
        "server cloudinary_server options (object 'assets');\n"
        "select * from cloudinary.bad_assets;"
    )
    assert "column 'public_id' expects integer" in err, err


def test_unsupported_object():
    err = psql_error(
        "create foreign table cloudinary.videos (x text) "
        "server cloudinary_server options (object 'videos');\n"
        "select * from cloudinary.videos;"
    )
    assert "unsupported object 'videos'" in err, err


# --------------------------------------------------------------------------
# modify
# --------------------------------------------------------------------------


def test_update_tags():
    psql(
        "update cloudinary.assets set tags = '[\"sale\", \"summer\"]'::jsonb "
        "where asset_folder = 'products' and public_id like 'products/shoe%';"
    )
    puts = [r for r in requests() if r["method"] == "PUT"]
    assert len(puts) == 5, puts
    assert all(p["body"] == "tags=sale%2Csummer" for p in puts), puts
    assert all(p["content_type"] == "application/x-www-form-urlencoded" for p in puts)
    rows, _ = psql(f"select tags from cloudinary.assets where asset_id = '{SHOE_RED_ID}';")
    assert rows == [['["sale", "summer"]']], rows


def test_update_context_and_metadata():
    psql(
        "update cloudinary.assets set context = '{\"alt\": \"A=b|c\"}', "
        "metadata = '{\"sku\": \"SKU-9\"}' "
        f"where asset_id = '{SHOE_RED_ID}';"
    )
    put = [r for r in requests() if r["method"] == "PUT"][0]
    assert put["path"] == f"/v1_1/demo/resources/{SHOE_RED_ID}"
    assert "context=alt%3DA%5C%3Db%5C%7Cc" in put["body"], put
    assert "metadata=sku%3DSKU-9" in put["body"], put
    rows, _ = psql(f"select context, metadata from cloudinary.assets where asset_id = '{SHOE_RED_ID}';")
    assert rows == [['{"alt": "A=b|c"}', '{"sku": "SKU-9"}']], rows


def test_update_appends_tag_by_public_id():
    psql(
        "update cloudinary.assets set tags = tags || '[\"featured\"]'::jsonb "
        "where public_id = 'products/shoe-blue';"
    )
    puts = [r for r in requests() if r["method"] == "PUT"]
    assert [p["body"] for p in puts] == ["tags=sale%2Csummer%2Cfeatured"], puts
    assert search_bodies()[0]["with_field"] == ["tags"]


def test_update_validation():
    err = psql_error(f"update cloudinary.assets set tags = '\"sale\"' where asset_id = '{SHOE_RED_ID}';")
    assert "tags must be a JSON array" in err, err
    err = psql_error(f"update cloudinary.assets set context = '{{\"a\": {{\"b\": 1}}}}' where asset_id = '{SHOE_RED_ID}';")
    assert "flat JSON object" in err, err
    err = psql_error(f"update cloudinary.assets set public_id = 'x' where asset_id = '{SHOE_RED_ID}';")
    assert "cannot update column 'public_id'" in err, err
    assert not [r for r in requests() if r["method"] == "PUT"]


def test_max_updates():
    err = psql_error(
        "update cloudinary_capped.assets set tags = '[]' where asset_folder = 'products';"
    )
    assert "max_updates" in err, err
    assert len([r for r in requests() if r["method"] == "PUT"]) == 1


def test_insert_and_delete_rejected():
    err = psql_error("insert into cloudinary.assets (public_id) values ('x');")
    assert "insert is not supported" in err, err
    err = psql_error(f"delete from cloudinary.assets where asset_id = '{SHOE_RED_ID}';")
    assert "delete is not supported" in err, err


def test_read_only_objects():
    err = psql_error(
        "create foreign table cloudinary.folders_rw (name text, path text) "
        "server cloudinary_server options (object 'folders', rowid_column 'path');\n"
        "update cloudinary.folders_rw set name = 'x';"
    )
    assert "folders is read-only" in err, err


def test_update_requires_rowid_column():
    err = psql_error(
        "create foreign table cloudinary.assets_norowid (asset_id text, tags jsonb) "
        "server cloudinary_server options (object 'assets');\n"
        "update cloudinary.assets_norowid set tags = '[]';"
    )
    assert "rowid_column" in err, err


# --------------------------------------------------------------------------
# errors, rate limits, options
# --------------------------------------------------------------------------


def test_bad_credentials():
    err = psql_error("select * from cloudinary_badauth.usage;")
    assert "check api_key and secret" in err, err
    assert "wrong_secret" not in err


def test_rate_limited():
    err = psql_error("select * from cloudinary_ratelimited.usage;")
    assert "HTTP 420" in err and "Wed, 03 Oct 2012 08:00:00 GMT" in err, err
    assert len(requests()) == 1, "must not retry"


def test_low_rate_limit_notice():
    _, err = psql("select plan from cloudinary_lowlimit.usage;")
    assert "10 of 500 requests left" in err, err


def test_server_error():
    err = psql_error("select * from cloudinary_broken.usage;")
    assert "HTTP 500" in err and "General Error" in err, err


def test_option_validation():
    for opts, expected in [
        ("cloud_name 'Bad Name', api_key 'k', api_secret 's'", "invalid cloud_name"),
        ("cloud_name 'demo', api_secret 's'", "api_key"),
        ("cloud_name 'demo', api_key 'k'", "api_secret_id"),
        ("cloud_name 'demo', api_key 'k', api_secret 's', api_secret_id 'x'", "only one"),
        ("cloud_name 'demo', api_key 'k', api_secret 's', max_pages '0'", "max_pages"),
    ]:
        err = psql_error(
            "drop server if exists bad_server cascade;\n"
            "create server bad_server foreign data wrapper wasm_wrapper options ("
            "fdw_package_url 'file:///cloudinary_fdw.wasm', "
            "fdw_package_name 'cloudinary:cloudinary-fdw', fdw_package_version '0.1.0', "
            f"api_url 'http://{MOCK_HOST}:8080/v1_1', allow_insecure_api_url 'true', {opts});\n"
            "create foreign table bad_usage (plan text) server bad_server options (object 'usage');\n"
            "select * from bad_usage;"
        )
        assert expected in err, (opts, err)
    psql("drop server if exists bad_server cascade;", check=False)


def test_api_url_validation():
    for opts, expected in [
        (f"api_url 'http://{MOCK_HOST}:8080/v1_1'", "allow_insecure_api_url"),
        (f"api_url 'http://{MOCK_HOST}:8080/v1_1', allow_insecure_api_url 'yes'", "allow_insecure_api_url"),
        ("api_url 'ftp://example.com/v1_1', allow_insecure_api_url 'true'", "must be an https:// URL"),
        ("api_url 'https://user:pw@example.com/v1_1'", "credentials"),
        ("api_url 'https://example.com/v1_1?token=hunter2'", "query string"),
    ]:
        err = psql_error(
            "drop server if exists bad_server cascade;\n"
            "create server bad_server foreign data wrapper wasm_wrapper options ("
            "fdw_package_url 'file:///cloudinary_fdw.wasm', "
            "fdw_package_name 'cloudinary:cloudinary-fdw', fdw_package_version '0.1.0', "
            f"cloud_name 'demo', api_key 'k', api_secret 's', {opts});\n"
            "create foreign table bad_usage (plan text) server bad_server options (object 'usage');\n"
            "select * from bad_usage;"
        )
        assert "'api_url'" in err and expected in err, (opts, err)
        assert "hunter2" not in err and "user:pw" not in err, (opts, err)
    assert requests() == [], "a rejected api_url must not be contacted"
    psql("drop server if exists bad_server cascade;", check=False)


def test_import_limit_to_and_except():
    rows, _ = psql(
        "drop schema if exists imp cascade; create schema imp;\n"
        "import foreign schema cloudinary limit to (usage, folders) from server cloudinary_server into imp;\n"
        "select foreign_table_name from information_schema.foreign_tables "
        "where foreign_table_schema = 'imp' order by 1;"
    )
    assert col(rows) == ["folders", "usage"], rows
    rows, _ = psql(
        "drop schema imp cascade; create schema imp;\n"
        "import foreign schema cloudinary except (usage) from server cloudinary_server into imp;\n"
        "select foreign_table_name from information_schema.foreign_tables "
        "where foreign_table_schema = 'imp' order by 1;\n"
        "drop schema imp cascade;"
    )
    assert col(rows) == [
        "asset_derived", "asset_versions", "assets", "folders", "metadata_fields", "streaming_profiles",
        "tags", "transformations", "triggers", "upload_mappings", "upload_presets", "usage_history",
    ], rows


def test_import_from_server_with_quoted_name():
    rows, _ = psql(
        'drop server if exists "odd ""name"" srv" cascade;\n'
        'create server "odd ""name"" srv" foreign data wrapper wasm_wrapper options ('
        "fdw_package_url 'file:///cloudinary_fdw.wasm', "
        "fdw_package_name 'cloudinary:cloudinary-fdw', fdw_package_version '0.1.0', "
        f"api_url 'http://{MOCK_HOST}:8080/v1_1', allow_insecure_api_url 'true', "
        "cloud_name 'demo', api_key 'test_key', api_secret 'test_secret');\n"
        "drop schema if exists imp_odd cascade; create schema imp_odd;\n"
        'import foreign schema cloudinary limit to (usage) from server "odd ""name"" srv" into imp_odd;\n'
        "select s.srvname from pg_foreign_table t "
        "join pg_foreign_server s on s.oid = t.ftserver "
        "where t.ftrelid = 'imp_odd.usage'::regclass;\n"
        "select plan from imp_odd.usage;\n"
        'drop schema imp_odd cascade; drop server "odd ""name"" srv" cascade;'
    )
    assert rows[0] == ['odd "name" srv'], rows
    assert len(rows) == 2, rows


def test_acceptance_sql():
    """Run tests/sql/acceptance.sql and compare with acceptance.out."""
    proc = subprocess.run(
        # stderr merged in-container so notices and errors sit under their query
        ["docker", "exec", "-i", DB, "sh", "-c", "psql -X -a -U supabase_admin -d postgres 2>&1"],
        input=(SQL_DIR / "acceptance.sql").read_text(),
        capture_output=True, text=True,
    )
    actual = proc.stdout + proc.stderr
    ALL_OUTPUT.append(actual)
    expected_path = SQL_DIR / "acceptance.out"
    if os.environ.get("UPDATE_EXPECTED"):
        expected_path.write_text(actual)
    expected = expected_path.read_text()
    if actual != expected:
        import difflib
        diff = "".join(difflib.unified_diff(
            expected.splitlines(True), actual.splitlines(True), "expected", "actual"))
        raise AssertionError(f"acceptance output differs:\n{diff}")


def test_no_credentials_in_output():
    text = "\n".join(ALL_OUTPUT)
    assert SECRET not in text, "api secret leaked into output"
    assert TOKEN not in text, "auth token leaked into output"
    assert "wrong_secret" not in text


# --------------------------------------------------------------------------


def main():
    setup()
    tests = [(n, f) for n, f in globals().items() if n.startswith("test_") and callable(f)]
    # the credential scan must see every other test's output
    tests.sort(key=lambda t: t[0] == "test_no_credentials_in_output")
    selected = sys.argv[1:]
    failed = 0
    for name, fn in tests:
        if selected and not any(s in name for s in selected):
            continue
        reset()
        try:
            fn()
            print(f"ok   {name}")
        except Exception:
            failed += 1
            print(f"FAIL {name}")
            traceback.print_exc()
    print(f"\n{failed} failed" if failed else "\nall passed")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
