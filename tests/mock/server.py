"""Mock Cloudinary Admin + Search API for integration tests.

Serves fixtures from ./fixtures, evaluates the subset of the Search API
expression language the wrapper emits, pages with next_cursor, applies
updates in memory, and records every request so tests can assert exactly
what the wrapper sent.

The config listings (tags, transformations, upload presets and mappings) and
derived assets return at most LIST_PAGE rows per page, whatever max_results
asks for, so tests exercise cursor following with small fixtures. Usage
reports by date accept only the real API's window: three months ago up to
yesterday (UTC).

Special cloud names trigger error responses:
  ratelimited -> 420 with X-FeatureRateLimit-Reset
  lowlimit    -> 200 with only 10 of 500 requests remaining
  broken      -> 500 with a Cloudinary-style error body

Test control endpoints (no auth):
  GET  /__requests   recorded requests, oldest first
  POST /__reset      clear recorded requests and restore fixtures
  POST /__clear      clear recorded requests only

Stdlib only: python3 server.py [port]
"""

import base64
import copy
import json
import re
import sys
from datetime import date, datetime, timedelta, timezone
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from urllib.parse import parse_qs, unquote, urlsplit

API_KEY = "test_key"
API_SECRET = "test_secret"
RESET = "Wed, 03 Oct 2012 08:00:00 GMT"
FIXTURES = Path(__file__).parent / "fixtures"
LIST_PAGE = 3


def load(name):
    return json.loads((FIXTURES / name).read_text())


STATE = {}
REQUESTS = []


def reset():
    STATE["assets"] = load("assets.json")
    STATE["folders"] = load("folders.json")
    STATE["metadata_fields"] = load("metadata_fields.json")
    STATE["usage"] = load("usage.json")
    for name in ("upload_presets", "upload_mappings", "transformations", "streaming_profiles",
                 "triggers", "tags", "derived", "versions"):
        STATE[name] = load(f"{name}.json")
    REQUESTS.clear()


# --------------------------------------------------------------------------
# Search expression evaluation (only the forms the wrapper generates)
# --------------------------------------------------------------------------


def split_top(expr, sep):
    """Split on `sep` outside quotes and parentheses."""
    parts, depth, quoted, buf, i = [], 0, False, "", 0
    while i < len(expr):
        c = expr[i]
        if quoted:
            buf += c
            if c == "\\" and i + 1 < len(expr):
                buf += expr[i + 1]
                i += 1
            elif c == '"':
                quoted = False
        elif c == '"':
            quoted, buf = True, buf + c
        elif c == "(":
            depth, buf = depth + 1, buf + c
        elif c == ")":
            depth, buf = depth - 1, buf + c
        elif depth == 0 and expr.startswith(sep, i):
            parts.append(buf)
            buf = ""
            i += len(sep)
            continue
        else:
            buf += c
        i += 1
    parts.append(buf)
    return [p.strip() for p in parts]


TERM = re.compile(r"^(\w+)(>=|<=|=|>|<|:)(.+)$")


def unquote_value(v):
    if v.startswith('"') and v.endswith('"'):
        return re.sub(r"\\(.)", r"\1", v[1:-1])
    return v


def match_term(asset, term):
    if term.startswith("(") and term.endswith(")"):
        return any(match_term(asset, t) for t in split_top(term[1:-1], " OR "))
    m = TERM.match(term)
    if not m:
        raise ValueError(f"unsupported term: {term}")
    field, op, raw = m.groups()
    value = unquote_value(raw)
    actual = asset.get(field)
    if field == "tags":
        return op == "=" and value in (actual or [])
    if op == ":":
        if not value.endswith("*"):
            raise ValueError(f"unsupported term: {term}")
        return str(actual or "").lower().startswith(value[:-1].lower())
    if actual is None:
        return False
    if field == "format" and op == "=":
        return str(actual).lower() == value.lower()
    if isinstance(actual, (int, float)):
        value = float(value)
    elif field == "created_at":
        # compare ISO 8601 UTC strings lexically
        actual = actual.replace("+00:00", "Z")
    return {
        "=": actual == value,
        ">": actual > value,
        "<": actual < value,
        ">=": actual >= value,
        "<=": actual <= value,
    }[op]


def search(body):
    expr = body.get("expression")
    assets = [a for a in STATE["assets"] if a.get("status", "active") == "active"]
    if expr:
        terms = split_top(expr, " AND ")
        assets = [a for a in assets if all(match_term(a, t) for t in terms)]
    # default order: newest first
    assets.sort(key=lambda a: a["created_at"], reverse=True)
    for spec in reversed(body.get("sort_by") or []):
        (field, direction), = spec.items()
        assets.sort(key=lambda a: a.get(field), reverse=direction == "desc")
    with_field = set(body.get("with_field") or [])
    rows = []
    for a in assets:
        row = {k: v for k, v in a.items() if k not in ("tags", "context", "metadata")}
        for f in with_field & {"tags", "context", "metadata"}:
            row[f] = a.get(f, [] if f == "tags" else {})
        rows.append(row)
    return rows


def parent_of(path):
    return path.rsplit("/", 1)[0] if "/" in path else ""


def months_ago(d, n):
    m = d.month - n
    y, m = d.year + (m - 1) // 12, (m - 1) % 12 + 1
    return d.replace(year=y, month=m)


def usage_for(day):
    """The usage report for one day, or an error message."""
    try:
        d = date.fromisoformat(day)
    except ValueError:
        return None, "Invalid date"
    today = datetime.now(timezone.utc).date()
    if not months_ago(today, 3) <= d <= today - timedelta(days=1):
        return None, "Date must be between yesterday and 3 months ago"
    report = copy.deepcopy(STATE["usage"])
    report["date_requested"] = f"{day}T00:00:00Z"
    # daily figures that differ per day, so tests can tell reports apart
    report["requests"] = d.day
    report["bandwidth"]["usage"] = d.day * 1000
    return report, None


def page(rows, max_results, cursor):
    start = int(cursor or 0)
    end = start + max_results
    nxt = str(end) if end < len(rows) else None
    return rows[start:end], nxt


# --------------------------------------------------------------------------
# HTTP handler
# --------------------------------------------------------------------------


class Handler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, *args):
        pass

    def send_json(self, status, obj, headers=None):
        data = json.dumps(obj).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        for k, v in (headers or {}).items():
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(data)

    def error(self, status, message, headers=None):
        self.send_json(status, {"error": {"message": message}}, headers)

    def handle_any(self, method):
        url = urlsplit(self.path)
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length).decode() if length else ""

        if url.path == "/__requests":
            return self.send_json(200, REQUESTS)
        if url.path == "/__reset":
            reset()
            return self.send_json(200, {"ok": True})
        if url.path == "/__clear":
            REQUESTS.clear()
            return self.send_json(200, {"ok": True})

        REQUESTS.append(
            {
                "method": method,
                "path": url.path,
                "query": {k: v[0] for k, v in parse_qs(url.query).items()},
                "body": body,
                "content_type": self.headers.get("Content-Type"),
            }
        )

        m = re.match(r"^/v1_1/([^/]+)/(.*)$", url.path)
        if not m:
            return self.error(404, "unknown route")
        cloud, route = m.group(1), m.group(2)

        expected = base64.b64encode(f"{API_KEY}:{API_SECRET}".encode()).decode()
        if self.headers.get("Authorization") != f"Basic {expected}":
            return self.error(401, f"Invalid api_key or secret for {cloud}")
        if cloud == "ratelimited":
            return self.error(
                420,
                "Rate Limit Exceeded",
                {
                    "X-FeatureRateLimit-Limit": "500",
                    "X-FeatureRateLimit-Remaining": "0",
                    "X-FeatureRateLimit-Reset": RESET,
                },
            )
        if cloud == "broken":
            return self.error(500, "General Error")

        remaining = "10" if cloud == "lowlimit" else "499"
        rl = {
            "X-FeatureRateLimit-Limit": "500",
            "X-FeatureRateLimit-Remaining": remaining,
            "X-FeatureRateLimit-Reset": RESET,
        }

        if method == "POST" and route == "resources/search":
            req = json.loads(body or "{}")
            try:
                rows = search(req)
            except ValueError as e:
                return self.error(400, str(e))
            max_results = req.get("max_results", 50)
            if max_results > 500:
                return self.error(400, "max_results must be <= 500")
            rows, nxt = page(rows, max_results, req.get("next_cursor"))
            resp = {"total_count": len(rows), "time": 1, "resources": rows}
            if nxt:
                resp["next_cursor"] = nxt
            return self.send_json(200, resp, rl)

        q = {k: v[0] for k, v in parse_qs(url.query).items()}

        m = re.match(r"^resources/([0-9a-f]{32})$", route)
        if m:
            asset = next((a for a in STATE["assets"] if a["asset_id"] == m.group(1)), None)
            if asset is None:
                return self.error(404, f"Resource not found - {m.group(1)}")
            if method == "GET":
                full = dict(asset)
                full["context"] = {"custom": asset.get("context", {})}
                # derived assets page with derived_next_cursor (max 100 per page)
                max_results = int(q.get("max_results", 10))
                if max_results > 100:
                    return self.error(400, "max_results must be <= 100")
                derived = STATE["derived"].get(asset["asset_id"], [])
                rows, nxt = page(derived, min(max_results, LIST_PAGE), q.get("derived_next_cursor"))
                full["derived"] = rows
                if nxt:
                    full["derived_next_cursor"] = nxt
                if q.get("versions") == "true":
                    full["versions"] = STATE["versions"].get(asset["asset_id"], [])
                return self.send_json(200, full, rl)
            if method == "PUT":
                form = {k: v[0] for k, v in parse_qs(body, keep_blank_values=True).items()}
                if "tags" in form:
                    asset["tags"] = [t for t in form["tags"].split(",") if t]
                for key in ("context", "metadata"):
                    if key in form:
                        pairs = [p for p in re.split(r"(?<!\\)\|", form[key]) if p]
                        parsed = {}
                        for p in pairs:
                            k, v = re.split(r"(?<!\\)=", p, maxsplit=1)
                            parsed[k] = re.sub(r"\\(.)", r"\1", v)
                        if key == "context":
                            asset["context"] = parsed
                        else:
                            asset.setdefault("metadata", {}).update(parsed)
                return self.send_json(200, asset, rl)

        if method == "GET" and route == "folders/search":
            q = {k: v[0] for k, v in parse_qs(url.query).items()}
            folders = sorted(STATE["folders"], key=lambda f: f["path"])
            rows, nxt = page(folders, int(q.get("max_results", 50)), q.get("next_cursor"))
            return self.send_json(
                200, {"folders": rows, "next_cursor": nxt, "total_count": len(folders)}, rl
            )

        if method == "GET" and (route == "folders" or route.startswith("folders/")):
            parent = unquote(route[len("folders/"):]) if route != "folders" else ""
            folders = STATE["folders"]
            if parent and not any(f["path"] == parent for f in folders):
                return self.error(404, f"Can't find folder with path {parent}")
            children = [f for f in folders if parent_of(f["path"]) == parent]
            q = {k: v[0] for k, v in parse_qs(url.query).items()}
            rows, nxt = page(children, int(q.get("max_results", 10)), q.get("next_cursor"))
            return self.send_json(
                200, {"folders": rows, "next_cursor": nxt, "total_count": len(children)}, rl
            )

        listings = {
            "upload_presets": "presets",
            "upload_mappings": "mappings",
            "transformations": "transformations",
        }
        if method == "GET" and route in listings:
            max_results = int(q.get("max_results", 10))
            if max_results > 500:
                return self.error(400, "max_results must be <= 500")
            rows, nxt = page(STATE[route], min(max_results, LIST_PAGE), q.get("next_cursor"))
            resp = {listings[route]: rows}
            if nxt:
                resp["next_cursor"] = nxt
            return self.send_json(200, resp, rl)

        m = re.match(r"^tags/(\w+)$", route)
        if method == "GET" and m:
            if m.group(1) not in STATE["tags"]:
                return self.error(400, f"Invalid resource type {m.group(1)}")
            max_results = int(q.get("max_results", 10))
            if max_results > 500:
                return self.error(400, "max_results must be <= 500")
            tags = [t for t in STATE["tags"][m.group(1)] if t.startswith(q.get("prefix", ""))]
            rows, nxt = page(tags, min(max_results, LIST_PAGE), q.get("next_cursor"))
            resp = {"tags": rows}
            if nxt:
                resp["next_cursor"] = nxt
            return self.send_json(200, resp, rl)

        if method == "GET" and route == "streaming_profiles":
            return self.send_json(200, {"data": STATE["streaming_profiles"]}, rl)
        if method == "GET" and route == "triggers":
            triggers = STATE["triggers"]
            return self.send_json(200, {"triggers": triggers, "total": len(triggers)}, rl)

        if method == "GET" and route == "metadata_fields":
            return self.send_json(200, {"metadata_fields": STATE["metadata_fields"]}, rl)
        if method == "GET" and route == "usage":
            if "date" not in q:
                return self.send_json(200, STATE["usage"], rl)
            report, err = usage_for(q["date"])
            if err:
                return self.error(400, err)
            return self.send_json(200, report, rl)

        return self.error(404, f"unknown route {method} {route}")

    def do_GET(self):
        self.handle_any("GET")

    def do_POST(self):
        self.handle_any("POST")

    def do_PUT(self):
        self.handle_any("PUT")

    def do_DELETE(self):
        self.handle_any("DELETE")


if __name__ == "__main__":
    reset()
    port = int(sys.argv[1]) if len(sys.argv) > 1 else 8080
    ThreadingHTTPServer(("0.0.0.0", port), Handler).serve_forever()
