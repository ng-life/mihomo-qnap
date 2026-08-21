#!/usr/bin/env bash
set -euo pipefail

project_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
test_root="$(mktemp -d /tmp/mihomo-qnap-smoke.XXXXXX)"
cleanup() {
  status=$?
  if [[ "$status" -ne 0 && -f "$test_root/var/mihomo.log" ]]; then
    echo "Mihomo smoke-test log:" >&2
    sed -n '1,200p' "$test_root/var/mihomo.log" >&2
  fi
  QPKG_ROOT_OVERRIDE="$test_root" "$test_root/mihomo-qnap.sh" stop >/dev/null 2>&1 || true
  find "$test_root" -depth -delete 2>/dev/null || true
  return "$status"
}
trap cleanup EXIT

mkdir -p "$test_root/bin" "$test_root/var/ui"
cp "$project_dir/x86_64/bin/mihomo" "$test_root/bin/mihomo"
cp "$project_dir/shared/mihomo-qnap.sh" "$test_root/mihomo-qnap.sh"
cp -a "$project_dir/shared/var/ui"/. "$test_root/var/ui/"
QPKG_ROOT_OVERRIDE="$test_root" \
MIHOMO_ENABLE_OVERRIDE=TRUE \
MIHOMO_MIXED_PORT_OVERRIDE=17890 \
MIHOMO_CONTROLLER_BIND_OVERRIDE=127.0.0.1:19090 \
MIHOMO_HEALTH_URL_OVERRIDE=http://127.0.0.1:19090/ui/ \
  "$test_root/mihomo-qnap.sh" start
[[ "$(stat -c '%a' "$test_root/var/config.yaml")" == "600" ]]
secret="$(sed -n 's/^secret: "\(.*\)"/\1/p' "$test_root/var/config.yaml")"
[[ "$secret" =~ ^[0-9a-f]{48}$ ]]
curl -fsS --retry 5 --retry-connrefused -o /dev/null http://127.0.0.1:19090/ui/
unauthorized_status="$(curl -sS -o /dev/null -w '%{http_code}' http://127.0.0.1:19090/version)"
[[ "$unauthorized_status" == "401" ]]
curl -fsS -H "Authorization: Bearer $secret" http://127.0.0.1:19090/version | grep -q 'version'
QPKG_ROOT_OVERRIDE="$test_root" "$test_root/mihomo-qnap.sh" stop
[[ ! -e "$test_root/var/mihomo.pid" ]]
echo "Lifecycle and HTTP smoke test passed."
