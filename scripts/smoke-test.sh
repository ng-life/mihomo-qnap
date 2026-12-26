#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
test_root="$(mktemp -d /tmp/mihomo-qnap-smoke.XXXXXX)"
manager_port="$((19000 + $$ % 500))"
controller_port="$((20000 + $$ % 500))"
mixed_text_port="$((21000 + $$ % 500))"
mixed_url_port="$((22000 + $$ % 500))"
source_port="$((23000 + $$ % 500))"
source_pid=""
manager_pid=""
kernel_pid=""

cleanup() {
  status=$?
  if [[ "$status" -ne 0 ]]; then
    for log in "$test_root/var/private/manager.log" "$test_root/var/private/kernel.log" "$test_root/source.log"; do
      if [[ -f "$log" ]]; then
        echo "Smoke-test log: $log" >&2
        sed -n '1,160p' "$log" >&2
      fi
    done
  fi
  QPKG_ROOT_OVERRIDE="$test_root" "$test_root/mihomo-qnap.sh" stop >/dev/null 2>&1 || true
  if [[ -n "$source_pid" ]] && kill -0 "$source_pid" 2>/dev/null; then
    kill "$source_pid" 2>/dev/null || true
    wait "$source_pid" 2>/dev/null || true
  fi
  find "$test_root" -depth -delete 2>/dev/null || true
  return "$status"
}
trap cleanup EXIT

mkdir -p "$test_root/bin" "$test_root/var/ui" "$test_root/source"
cp "$project_dir/x86_64/bin/mihomo" "$test_root/bin/mihomo"
cp "$project_dir/x86_64/bin/mihomo-qnap-manager" "$test_root/bin/mihomo-qnap-manager"
cp "$project_dir/shared/mihomo-qnap.sh" "$test_root/mihomo-qnap.sh"
cp -a "$project_dir/shared/var/ui"/. "$test_root/var/ui/"
printf 'legacy startup log\n' >"$test_root/var/manager.log"

QPKG_ROOT_OVERRIDE="$test_root" \
MIHOMO_ENABLE_OVERRIDE=TRUE \
MIHOMO_MANAGER_LISTEN_OVERRIDE="127.0.0.1:$manager_port" \
MIHOMO_CONTROLLER_LISTEN_OVERRIDE="127.0.0.1:$controller_port" \
MIHOMO_HEALTH_URL_OVERRIDE="http://127.0.0.1:$manager_port/healthz" \
  "$test_root/mihomo-qnap.sh" start
private_dir="$test_root/var/private"
manager_pid="$(cat "$private_dir/manager.pid")"
[[ ! -e "$test_root/var/manager.log" ]]
grep -Fq 'legacy startup log' "$private_dir/manager.log"

# Public health endpoint works; all UI, control, and Clash proxy routes reject unauthenticated access
curl -fsS "http://127.0.0.1:$manager_port/healthz" | grep -Fxq ok
for protected_path in "/" "/config.js" "/api/status" "/api/control/info" "/clash/version"; do
  unauth_code="$(curl -sS -o /dev/null -w '%{http_code}' "http://127.0.0.1:$manager_port${protected_path}")"
  [[ "$unauth_code" == "401" ]] || { echo "Expected 401 on $protected_path, got $unauth_code" >&2; exit 1; }
done

admin_curl="$test_root/admin-curl.conf"
printf 'user = "%s"\n' "$(cat "$private_dir/admin-auth.txt")" >"$admin_curl"
chmod 600 "$admin_curl"
panel_token="$(cat "$private_dir/panel-token.txt")"
panel_curl="$test_root/panel-curl.conf"
printf 'header = "Authorization: Bearer %s"\n' "$panel_token" >"$panel_curl"
chmod 600 "$panel_curl"

# Authenticated MetaCubeXD index and dynamic config.js
curl -fsS --config "$admin_curl" "http://127.0.0.1:$manager_port/" | grep -Fq 'MetaCubeXD'
config_js="$test_root/config.js"
curl -fsS --config "$admin_curl" "http://127.0.0.1:$manager_port/config.js" >"$config_js"
grep -Fq "window.__METACUBEXD_CONFIG__" "$config_js"
grep -Fq "window.metacubexd" "$config_js"
if grep -Ff "$private_dir/controller-secret.txt" "$config_js" >/dev/null; then
  echo "config.js exposed the controller secret" >&2
  exit 1
fi

# Double-slash normalization (defends against QTS ProxyPass quirks)
curl -fsS --path-as-is --config "$admin_curl" "http://127.0.0.1:$manager_port//api/status" >"$test_root/status.json"
grep -Fq '"configured":false' "$test_root/status.json"
grep -Fq '"running":false' "$test_root/status.json"
[[ ! -e "$private_dir/kernel.pid" ]]

# Control API info and stopped kernel state
curl -fsS --config "$panel_curl" "http://127.0.0.1:$manager_port/api/control/info" >"$test_root/info.json"
grep -Fq '"hasAgent":true' "$test_root/info.json"
grep -Fq '"profiles"' "$test_root/info.json"
grep -Fq '"kernel-control"' "$test_root/info.json"
curl -fsS --config "$panel_curl" "http://127.0.0.1:$manager_port/api/control/kernel/status" >"$test_root/kstatus.json"
grep -Fq '"status":"stopped"' "$test_root/kstatus.json"

# Clash proxy returns 503 while kernel is stopped
stopped_clash_code="$(curl -sS --config "$panel_curl" -o /dev/null -w '%{http_code}' "http://127.0.0.1:$manager_port/clash/version")"
[[ "$stopped_clash_code" == "503" ]]

# CSRF protection on Basic-Auth mutations
csrf_status="$(curl -sS --config "$admin_curl" -o /dev/null -w '%{http_code}' -X POST "http://127.0.0.1:$manager_port/api/restart")"
[[ "$csrf_status" == "403" ]]
csrf_control_status="$(curl -sS --config "$admin_curl" -o /dev/null -w '%{http_code}' -X POST "http://127.0.0.1:$manager_port/api/control/kernel/start")"
[[ "$csrf_control_status" == "403" ]]

# Create, validate, and activate a local profile via MetaCubeXD /api/control/profiles
profile_payload="$(python3 -c '
import json, sys
yaml = f"""mixed-port: {sys.argv[1]}
allow-lan: false
mode: rule
log-level: warning
external-controller: 0.0.0.0:19999
external-ui: /tmp/unsafe-ui
secret: explicit-smoke-test-placeholder
proxies: []
proxy-groups: []
rules:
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
curl -fsS --config "$admin_curl" "http://127.0.0.1:$manager_port/api/status" >"$test_root/status.json"
if grep -Ff "$private_dir/controller-secret.txt" "$test_root/status.json" >/dev/null; then
  echo "Status API exposed the controller secret" >&2
  exit 1
fi

# Verify same-origin Clash HTTP proxy injects controller secret transparently
curl -fsS --config "$panel_curl" "http://127.0.0.1:$manager_port/clash/version" | grep -q 'version'

# Verify same-origin Clash WebSocket proxy (/clash/traffic?token=...) receives live JSON
python3 - "$manager_port" "$panel_token" <<'PY'
import base64, os, socket, struct, sys

port = int(sys.argv[1])
token = sys.argv[2]
key = base64.b64encode(os.urandom(16)).decode()
sock = socket.create_connection(("127.0.0.1", port), timeout=5)
req = (
    f"GET /clash/traffic?token={token} HTTP/1.1\r\n"
    f"Host: 127.0.0.1:{port}\r\n"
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

# Verify SSE kernel log/state stream
sse_sample="$(curl -sS --max-time 2 "http://127.0.0.1:$manager_port/api/control/kernel/logs?token=$panel_token" || true)"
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
curl -fsS --config "$admin_curl" "http://127.0.0.1:$manager_port/api/status" >"$test_root/status.json"
if grep -Fq "$source_url" "$test_root/status.json"; then
  echo "Status API exposed the stored source URL" >&2
  exit 1
fi

# Verify private permissions
for private_file in admin-auth.txt controller-secret.txt panel-token.txt config.yaml source-mode.txt source-url.txt kernel.pid; do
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
echo "MetaCubeXD control API, same-origin Clash HTTP/WS proxy, subscription redaction, and lifecycle smoke test passed."
