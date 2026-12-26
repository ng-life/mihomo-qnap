#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
test_root="$(mktemp -d /tmp/mihomo-qnap-smoke.XXXXXX)"
manager_port="$((19000 + $$ % 500))"
controller_port="$((20000 + $$ % 500))"
mixed_text_port="$((21000 + $$ % 500))"
mixed_url_port="$((22000 + $$ % 500))"
source_port="$((23000 + $$ % 500))"
qts_auth_port="$((24000 + $$ % 500))"
source_pid=""
qts_auth_pid=""
manager_pid=""
kernel_pid=""

cleanup() {
  status=$?
  if [[ "$status" -ne 0 ]]; then
    for log in "$test_root/var/private/manager.log" "$test_root/var/private/kernel.log" "$test_root/source.log" "$test_root/qts-auth.log"; do
      if [[ -f "$log" ]]; then
        echo "Smoke-test log: $log" >&2
        sed -n '1,160p' "$log" >&2
      fi
    done
  fi
  QPKG_ROOT_OVERRIDE="$test_root" "$test_root/mihomo-qnap.sh" stop >/dev/null 2>&1 || true
  for pid in "$source_pid" "$qts_auth_pid"; do
    if [[ -n "$pid" ]] && kill -0 "$pid" 2>/dev/null; then
      kill "$pid" 2>/dev/null || true
      wait "$pid" 2>/dev/null || true
    fi
  done
  find "$test_root" -depth -delete 2>/dev/null || true
  return "$status"
}
trap cleanup EXIT

# Start a local mock QTS authLogin.cgi server to test admin, non-admin, and invalid NAS_SID cookies
python3 - "$qts_auth_port" >"$test_root/qts-auth.log" 2>&1 <<'PY' &
import sys
from http.server import BaseHTTPRequestHandler, HTTPServer
from urllib.parse import parse_qs, urlparse

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        parsed = urlparse(self.path)
        if parsed.path != "/cgi-bin/authLogin.cgi":
            self.send_response(404)
            self.end_headers()
            return
        sid = parse_qs(parsed.query).get("sid", [""])[0]
        if sid == "admin-sid-valid":
            body = "<QDocRoot><authPassed><![CDATA[1]]></authPassed><username><![CDATA[admin]]></username><isAdmin><![CDATA[1]]></isAdmin></QDocRoot>"
        elif sid == "guest-sid-valid":
            body = "<QDocRoot><authPassed><![CDATA[1]]></authPassed><username><![CDATA[guest]]></username><isAdmin><![CDATA[0]]></isAdmin></QDocRoot>"
        else:
            body = "<QDocRoot><authPassed><![CDATA[0]]></authPassed></QDocRoot>"
        raw = body.encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/xml")
        self.send_header("Content-Length", str(len(raw)))
        self.end_headers()
        self.wfile.write(raw)

    def log_message(self, format, *args):
        pass

HTTPServer(("127.0.0.1", int(sys.argv[1])), Handler).serve_forever()
PY
qts_auth_pid=$!
curl -fsS --retry 10 --retry-connrefused -o /dev/null "http://127.0.0.1:$qts_auth_port/cgi-bin/authLogin.cgi?sid=admin-sid-valid"

mkdir -p "$test_root/bin" "$test_root/var/ui" "$test_root/var/geodata" "$test_root/source"
cp "$project_dir/x86_64/bin/mihomo" "$test_root/bin/mihomo"
cp "$project_dir/x86_64/bin/mihomo-qnap-manager" "$test_root/bin/mihomo-qnap-manager"
cp "$project_dir/shared/mihomo-qnap.sh" "$test_root/mihomo-qnap.sh"
cp -a "$project_dir/shared/var/ui"/. "$test_root/var/ui/"
cp -a "$project_dir/shared/var/geodata"/. "$test_root/var/geodata/"
printf 'legacy startup log\n' >"$test_root/var/manager.log"
# Simulate a truncated partial GeoIP download left behind by an earlier timeout
printf 'truncated-partial-download' >"$test_root/var/geoip.metadb"

QPKG_ROOT_OVERRIDE="$test_root" \
MIHOMO_ENABLE_OVERRIDE=TRUE \
MIHOMO_MANAGER_LISTEN_OVERRIDE="127.0.0.1:$manager_port" \
MIHOMO_CONTROLLER_LISTEN_OVERRIDE="127.0.0.1:$controller_port" \
MIHOMO_HEALTH_URL_OVERRIDE="http://127.0.0.1:$manager_port/healthz" \
MIHOMO_QTS_AUTH_URL_OVERRIDE="http://127.0.0.1:$qts_auth_port/cgi-bin/authLogin.cgi" \
  "$test_root/mihomo-qnap.sh" start
private_dir="$test_root/var/private"
manager_pid="$(cat "$private_dir/manager.pid")"
[[ ! -e "$test_root/var/manager.log" ]]
grep -Fq 'legacy startup log' "$private_dir/manager.log"
[[ ! -e "$private_dir/admin-auth.txt" ]]

# Verify bundled GeoX databases were seeded and truncated geoip.metadb was repaired
for geo_file in geoip.metadb geosite.dat geoip.dat ASN.mmdb; do
  [[ -s "$test_root/var/$geo_file" ]] || { echo "Missing seeded GeoX file: $geo_file" >&2; exit 1; }
done
[[ "$(stat -c '%s' "$test_root/var/geoip.metadb")" -gt 1048576 ]] || { echo "geoip.metadb was not repaired" >&2; exit 1; }
[[ "$(stat -c '%a' "$private_dir/bundled-geodata.sha256")" == "600" ]]

# Public health endpoint works; all UI, control, and Clash proxy routes reject requests without NAS_SID
curl -fsS "http://127.0.0.1:$manager_port/healthz" | grep -Fxq ok
for protected_path in "/" "/config.js" "/api/status" "/api/control/info" "/clash/version"; do
  unauth_code="$(curl -sS -o /dev/null -w '%{http_code}' "http://127.0.0.1:$manager_port${protected_path}")"
  [[ "$unauth_code" == "401" ]] || { echo "Expected 401 on $protected_path, got $unauth_code" >&2; exit 1; }
done

# Pure QTS login mode must NEVER emit WWW-Authenticate: Basic popup header
unauth_headers="$test_root/unauth-headers.txt"
curl -sS -D "$unauth_headers" -H 'Accept: text/html' -o "$test_root/unauth.html" "http://127.0.0.1:$manager_port/"
if grep -iq '^www-authenticate:' "$unauth_headers"; then
  echo "Unexpected WWW-Authenticate header in pure QTS login mode" >&2
  exit 1
fi
grep -Fq '请先登录 QNAP QTS 管理员后台' "$test_root/unauth.html"

# Invalid NAS_SID returns 401; non-admin NAS_SID returns 403
bad_sid_code="$(curl -sS -H 'Cookie: NAS_SID=expired-sid' -o /dev/null -w '%{http_code}' "http://127.0.0.1:$manager_port/api/status")"
[[ "$bad_sid_code" == "401" ]]
guest_sid_code="$(curl -sS -H 'Cookie: NAS_SID=guest-sid-valid' -o /dev/null -w '%{http_code}' "http://127.0.0.1:$manager_port/api/status")"
[[ "$guest_sid_code" == "403" ]]

panel_token="$(cat "$private_dir/panel-token.txt")"

# Panel token alone WITHOUT a valid QTS admin NAS_SID cookie must still be rejected (logout enforcement)
token_only_code="$(curl -sS -H "Authorization: Bearer $panel_token" -o /dev/null -w '%{http_code}' "http://127.0.0.1:$manager_port/api/control/info")"
[[ "$token_only_code" == "401" ]]

qts_admin_curl="$test_root/qts-admin-curl.conf"
printf 'header = "Cookie: NAS_SID=admin-sid-valid"\n' >"$qts_admin_curl"
chmod 600 "$qts_admin_curl"

panel_curl="$test_root/panel-curl.conf"
printf 'header = "Cookie: NAS_SID=admin-sid-valid"\nheader = "Authorization: Bearer %s"\n' "$panel_token" >"$panel_curl"
chmod 600 "$panel_curl"

# Authenticated MetaCubeXD index and dynamic config.js (via QTS NAS_SID cookie)
curl -fsS --config "$qts_admin_curl" "http://127.0.0.1:$manager_port/" | grep -Fq 'MetaCubeXD'
config_js="$test_root/config.js"
curl -fsS --config "$qts_admin_curl" "http://127.0.0.1:$manager_port/config.js" >"$config_js"
grep -Fq "window.__METACUBEXD_CONFIG__" "$config_js"
grep -Fq "window.metacubexd" "$config_js"
if grep -Ff "$private_dir/controller-secret.txt" "$config_js" >/dev/null; then
  echo "config.js exposed the controller secret" >&2
  exit 1
fi

# Double-slash normalization (defends against QTS ProxyPass quirks)
curl -fsS --path-as-is --config "$qts_admin_curl" "http://127.0.0.1:$manager_port//api/status" >"$test_root/status.json"
grep -Fq '"configured":false' "$test_root/status.json"
grep -Fq '"running":false' "$test_root/status.json"
[[ ! -e "$private_dir/kernel.pid" ]]

# Control API info and stopped kernel state
curl -fsS --config "$panel_curl" "http://127.0.0.1:$manager_port/api/control/info" >"$test_root/info.json"
grep -Fq '"hasAgent":true' "$test_root/info.json"
grep -Fq '"profiles"' "$test_root/info.json"
grep -Fq '"kernel-control"' "$test_root/info.json"
grep -Fq '"geo-assets"' "$test_root/info.json"
curl -fsS --config "$panel_curl" "http://127.0.0.1:$manager_port/api/control/kernel/status" >"$test_root/kstatus.json"
grep -Fq '"status":"stopped"' "$test_root/kstatus.json"

# Clash proxy returns 503 while kernel is stopped
stopped_clash_code="$(curl -sS --config "$panel_curl" -o /dev/null -w '%{http_code}' "http://127.0.0.1:$manager_port/clash/version")"
[[ "$stopped_clash_code" == "503" ]]

# CSRF protection: cookie-only mutations without panel-token or X-Mihomo-QNAP: 1 must return 403
csrf_status="$(curl -sS --config "$qts_admin_curl" -o /dev/null -w '%{http_code}' -X POST "http://127.0.0.1:$manager_port/api/restart")"
[[ "$csrf_status" == "403" ]]
csrf_control_status="$(curl -sS --config "$qts_admin_curl" -o /dev/null -w '%{http_code}' -X POST "http://127.0.0.1:$manager_port/api/control/kernel/start")"
[[ "$csrf_control_status" == "403" ]]

# Create, validate, and activate a local profile via MetaCubeXD /api/control/profiles
profile_payload="$(python3 -c '
import json, sys
yaml = f"""mixed-port: {sys.argv[1]}
allow-lan: false
mode: rule
log-level: warning
geo-auto-update: true
geox-url:
  mmdb: http://127.0.0.1:1/offline
  asn: http://127.0.0.1:1/offline
  geoip: http://127.0.0.1:1/offline
  geosite: http://127.0.0.1:1/offline
external-controller: 0.0.0.0:19999
external-ui: /tmp/unsafe-ui
secret: explicit-smoke-test-placeholder
proxies: []
proxy-groups: []
rules:
  - GEOIP,cn,DIRECT,no-resolve
  - GEOIP,telegram,DIRECT,no-resolve
  - GEOSITE,cn,DIRECT
  - IP-ASN,13335,DIRECT,no-resolve
  - MATCH,DIRECT
"""
print(json.dumps({"name": "smoke-local", "content": yaml}))
' "$mixed_text_port")"

curl -fsS --config "$panel_curl" \
  -X POST -H 'Content-Type: application/json' \
  --data-binary "$profile_payload" \
  "http://127.0.0.1:$manager_port/api/control/profiles" >"$test_root/profile.json"
profile_id="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["id"])' "$test_root/profile.json")"

curl -fsS --config "$panel_curl" \
  -X POST "http://127.0.0.1:$manager_port/api/control/profiles/$profile_id/validate" | grep -Fq '"valid":true'

curl -fsS --config "$panel_curl" \
  -X POST "http://127.0.0.1:$manager_port/api/control/profiles/$profile_id/activate" >"$test_root/kstatus.json"
grep -Fq '"status":"running"' "$test_root/kstatus.json"
kernel_pid="$(cat "$private_dir/kernel.pid")"

# Simulate post-startup Geo corruption (atomic replace to avoid truncating mmap'd inode) and verify validate heals it
printf 'corrupt' >"$test_root/var/geoip.metadb.corrupt"
mv "$test_root/var/geoip.metadb.corrupt" "$test_root/var/geoip.metadb"
curl -fsS --config "$panel_curl" \
  -X POST "http://127.0.0.1:$manager_port/api/control/profiles/$profile_id/validate" | grep -Fq '"valid":true'
[[ "$(stat -c '%s' "$test_root/var/geoip.metadb")" -gt 1048576 ]] || { echo "geoip.metadb was not healed on validate" >&2; exit 1; }

# Verify failed online Geo update returns error without stopping the running kernel or damaging bundled data
geo_update_code="$(curl -sS --config "$panel_curl" -o "$test_root/geo-update.json" -w '%{http_code}' -X POST "http://127.0.0.1:$manager_port/api/control/geo/update")"
[[ "$geo_update_code" == "502" ]] || { echo "Expected 502 on offline geo update, got $geo_update_code" >&2; exit 1; }
curl -fsS --config "$panel_curl" "http://127.0.0.1:$manager_port/api/control/kernel/status" | grep -Fq '"status":"running"'
[[ "$(stat -c '%s' "$test_root/var/geoip.metadb")" -gt 1048576 ]] || { echo "geoip.metadb damaged after failed geo update" >&2; exit 1; }

# Normalized config enforces loopback controller & secret override
grep -Fq "external-controller: 127.0.0.1:$controller_port" "$private_dir/config.yaml"
grep -Fq "external-ui: $test_root/var/ui" "$private_dir/config.yaml"
if grep -Fq 'explicit-smoke-test-placeholder' "$private_dir/config.yaml"; then
  echo "Submitted controller secret was not replaced" >&2
  exit 1
fi

# Verify runtime config viewer and status endpoints never expose controller secret
curl -fsS --config "$panel_curl" "http://127.0.0.1:$manager_port/api/control/config/runtime" >"$test_root/runtime.yaml"
if grep -Ff "$private_dir/controller-secret.txt" "$test_root/runtime.yaml" >/dev/null; then
  echo "Runtime config API exposed the controller secret" >&2
  exit 1
fi
curl -fsS --config "$qts_admin_curl" "http://127.0.0.1:$manager_port/api/status" >"$test_root/status.json"
if grep -Ff "$private_dir/controller-secret.txt" "$test_root/status.json" >/dev/null; then
  echo "Status API exposed the controller secret" >&2
  exit 1
fi

# Verify same-origin Clash HTTP proxy injects controller secret transparently
curl -fsS --config "$panel_curl" "http://127.0.0.1:$manager_port/clash/version" | grep -q 'version'

# Verify WebSocket without panel-token is rejected (CSWSH protection), while NAS_SID + panel-token succeeds
python3 - "$manager_port" "$panel_token" <<'PY'
import base64, os, socket, struct, sys

port = int(sys.argv[1])
token = sys.argv[2]

def ws_handshake(path, cookie):
    key = base64.b64encode(os.urandom(16)).decode()
    sock = socket.create_connection(("127.0.0.1", port), timeout=5)
    req = (
        f"GET {path} HTTP/1.1\r\n"
        f"Host: 127.0.0.1:{port}\r\n"
        f"Cookie: {cookie}\r\n"
        f"Upgrade: websocket\r\n"
        f"Connection: Upgrade\r\n"
        f"Sec-WebSocket-Key: {key}\r\n"
        f"Sec-WebSocket-Version: 13\r\n\r\n"
    )
    sock.sendall(req.encode())
    buf = b""
    while b"\r\n\r\n" not in buf:
        chunk = sock.recv(4096)
        if not chunk:
            raise RuntimeError("EOF during WS handshake")
        buf += chunk
    header, rest = buf.split(b"\r\n\r\n", 1)
    return sock, header, rest

# Missing panel token -> 403 Forbidden
sock, header, _ = ws_handshake("/clash/traffic", "NAS_SID=admin-sid-valid")
sock.close()
assert b"403 " in header, f"Expected 403 for WS without token, got {header!r}"

# Valid NAS_SID + panel token -> 101 Switching Protocols + live traffic JSON
sock, header, rest = ws_handshake(f"/clash/traffic?token={token}", "NAS_SID=admin-sid-valid")
assert b"101 " in header, f"Unexpected WS response: {header!r}"
while len(rest) < 2:
    rest += sock.recv(4096)
length = rest[1] & 0x7F
offset = 2
if length == 126:
    while len(rest) < 4:
        rest += sock.recv(4096)
    length = struct.unpack("!H", rest[2:4])[0]
    offset = 4
while len(rest) < offset + length:
    rest += sock.recv(4096)
payload = rest[offset:offset + length].decode("utf-8", errors="replace")
assert '"up"' in payload and '"down"' in payload, f"Unexpected traffic frame: {payload!r}"
sock.close()
PY

# Verify SSE kernel log/state stream with QTS cookie + panel token
sse_sample="$(curl -sS --max-time 2 --config "$qts_admin_curl" "http://127.0.0.1:$manager_port/api/control/kernel/logs?token=$panel_token" || true)"
grep -Fq '"type":"state"' <<<"$sse_sample"

# Verify remote subscription import + refresh-and-activate + URL token redaction
cat >"$test_root/source/config.yaml" <<EOF
mixed-port: $mixed_url_port
allow-lan: false
mode: rule
log-level: warning
proxies: []
proxy-groups: []
rules:
  - MATCH,DIRECT
EOF
python3 -m http.server "$source_port" --bind 127.0.0.1 --directory "$test_root/source" >"$test_root/source.log" 2>&1 &
source_pid=$!
source_url="http://127.0.0.1:$source_port/config.yaml?token=smoke-secret-token"
curl -fsS --retry 10 --retry-connrefused -o /dev/null "$source_url"

import_payload="$(python3 -c 'import json, sys; print(json.dumps({"url": sys.argv[1], "name": "smoke-remote"}))' "$source_url")"
curl -fsS --config "$panel_curl" \
  -X POST -H 'Content-Type: application/json' \
  --data-binary "$import_payload" \
  "http://127.0.0.1:$manager_port/api/control/profiles/import" >"$test_root/remote.json"
remote_id="$(python3 -c 'import json, sys; print(json.load(open(sys.argv[1]))["id"])' "$test_root/remote.json")"
if grep -Fq 'smoke-secret-token' "$test_root/remote.json"; then
  echo "Profile API exposed subscription query token" >&2
  exit 1
fi

curl -fsS --config "$panel_curl" \
  -X POST "http://127.0.0.1:$manager_port/api/control/profiles/$remote_id/refresh-and-activate" >"$test_root/refresh.json"
grep -Fq '"status":"running"' "$test_root/refresh.json"
grep -Fq "mixed-port: $mixed_url_port" "$private_dir/config.yaml"
curl -fsS --config "$panel_curl" "http://127.0.0.1:$manager_port/clash/version" | grep -q 'version'

# Verify /api/status never exposes stored subscription URL
curl -fsS --config "$qts_admin_curl" "http://127.0.0.1:$manager_port/api/status" >"$test_root/status.json"
if grep -Fq "$source_url" "$test_root/status.json"; then
  echo "Status API exposed the stored source URL" >&2
  exit 1
fi

# Verify private permissions
for private_file in controller-secret.txt panel-token.txt config.yaml source-mode.txt source-url.txt bundled-geodata.sha256 kernel.pid; do
  [[ "$(stat -c '%a' "$private_dir/$private_file")" == "600" ]] || { echo "Bad mode on $private_file" >&2; exit 1; }
done
[[ "$(stat -c '%a' "$private_dir")" == "700" ]]
[[ "$(stat -c '%a' "$private_dir/profiles")" == "700" ]]
[[ "$(stat -c '%a' "$private_dir/profiles/index.json")" == "600" ]]
[[ "$(stat -c '%a' "$test_root/var")" == "755" ]]

# Verify clean shutdown stops both manager and kernel
QPKG_ROOT_OVERRIDE="$test_root" "$test_root/mihomo-qnap.sh" stop
[[ ! -e "$private_dir/manager.pid" ]]
[[ ! -e "$private_dir/kernel.pid" ]]
! kill -0 "$manager_pid" 2>/dev/null
! kill -0 "$kernel_pid" 2>/dev/null
echo "Pure QTS login mode, MetaCubeXD control API, Clash HTTP/WS proxy, and lifecycle smoke test passed."
