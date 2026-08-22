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

curl -fsS "http://127.0.0.1:$manager_port/healthz" | grep -Fxq ok
unauthorized_status="$(curl -sS -o /dev/null -w '%{http_code}' "http://127.0.0.1:$manager_port/api/status")"
[[ "$unauthorized_status" == "401" ]]
unauthorized_page_status="$(curl -sS -o /dev/null -w '%{http_code}' "http://127.0.0.1:$manager_port/")"
[[ "$unauthorized_page_status" == "401" ]]

admin_curl="$test_root/admin-curl.conf"
printf 'user = "%s"\n' "$(cat "$private_dir/admin-auth.txt")" >"$admin_curl"
chmod 600 "$admin_curl"
curl -fsS --config "$admin_curl" "http://127.0.0.1:$manager_port/" | grep -Fq '先提交配置，验证成功后才会启动代理内核'
status_file="$test_root/status.json"
curl -fsS --config "$admin_curl" "http://127.0.0.1:$manager_port/api/status" >"$status_file"
grep -Fq '"configured":false' "$status_file"
grep -Fq '"running":false' "$status_file"
[[ ! -e "$private_dir/kernel.pid" ]]

csrf_status="$(curl -sS --config "$admin_curl" -o /dev/null -w '%{http_code}' -X POST "http://127.0.0.1:$manager_port/api/restart")"
[[ "$csrf_status" == "403" ]]

cat >"$test_root/text-config.yaml" <<EOF
mixed-port: $mixed_text_port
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
EOF
curl -fsS --config "$admin_curl" \
  -X PUT -H 'Content-Type: text/plain' -H 'X-Mihomo-QNAP: 1' \
  --data-binary "@$test_root/text-config.yaml" \
  "http://127.0.0.1:$manager_port/api/config/text" >"$status_file"
grep -Fq '"configured":true' "$status_file"
grep -Fq '"running":true' "$status_file"
grep -Fq '"source_type":"text"' "$status_file"
kernel_pid="$(cat "$private_dir/kernel.pid")"
grep -Fq "external-controller: 127.0.0.1:$controller_port" "$private_dir/config.yaml"
grep -Fq "external-ui: $test_root/var/ui" "$private_dir/config.yaml"
if grep -Fq 'explicit-smoke-test-placeholder' "$private_dir/config.yaml"; then
  echo "Submitted controller secret was not replaced" >&2
  exit 1
fi

for private_file in admin-auth.txt controller-secret.txt config.yaml source-mode.txt kernel.pid; do
  [[ "$(stat -c '%a' "$private_dir/$private_file")" == "600" ]]
done
[[ "$(stat -c '%a' "$private_dir")" == "700" ]]
[[ "$(stat -c '%a' "$test_root/var")" == "755" ]]
controller_curl="$test_root/controller-curl.conf"
printf 'header = "Authorization: Bearer %s"\n' "$(cat "$private_dir/controller-secret.txt")" >"$controller_curl"
chmod 600 "$controller_curl"
curl -fsS --config "$controller_curl" "http://127.0.0.1:$controller_port/version" | grep -q 'version'
curl -fsS --config "$admin_curl" "http://127.0.0.1:$manager_port/api/status" >"$status_file"
if grep -Ff "$private_dir/controller-secret.txt" "$status_file" >/dev/null; then
  echo "Status API exposed the controller secret" >&2
  exit 1
fi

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
source_url="http://127.0.0.1:$source_port/config.yaml"
curl -fsS --retry 10 --retry-connrefused -o /dev/null "$source_url"
curl -fsS --config "$admin_curl" \
  -X PUT -H 'Content-Type: text/plain' -H 'X-Mihomo-QNAP: 1' \
  --data-binary "$source_url" \
  "http://127.0.0.1:$manager_port/api/config/url" >"$status_file"
grep -Fq '"running":true' "$status_file"
grep -Fq '"source_type":"url"' "$status_file"
grep -Fq '"source_url_set":true' "$status_file"
if grep -Fq "$source_url" "$status_file"; then
  echo "Status API exposed the stored source URL" >&2
  exit 1
fi
[[ "$(stat -c '%a' "$private_dir/source-url.txt")" == "600" ]]
grep -Fq "mixed-port: $mixed_url_port" "$private_dir/config.yaml"
curl -fsS --config "$controller_curl" "http://127.0.0.1:$controller_port/version" | grep -q 'version'

QPKG_ROOT_OVERRIDE="$test_root" "$test_root/mihomo-qnap.sh" stop
[[ ! -e "$private_dir/manager.pid" ]]
[[ ! -e "$private_dir/kernel.pid" ]]
! kill -0 "$manager_pid" 2>/dev/null
! kill -0 "$kernel_pid" 2>/dev/null
echo "Unconfigured, authenticated text/URL configuration, child readiness, and lifecycle smoke test passed."
