# Mihomo for QNAP

[![Build x86_64 QPKG](https://github.com/ng-life/mihomo-qnap/actions/workflows/build-release.yml/badge.svg)](https://github.com/ng-life/mihomo-qnap/actions/workflows/build-release.yml)

An installable QPKG for x86_64 QNAP NAS devices. It packages the official
[Mihomo](https://github.com/MetaCubeX/mihomo) proxy kernel and
[Zashboard](https://github.com/Zephyruso/zashboard).

## Defaults

- Mixed HTTP/SOCKS proxy: `0.0.0.0:7890`
- Controller and dashboard: `http://NAS-IP:9090/ui/`
- Configuration: `<Install_Path>/var/config.yaml` (mode `0600`)
- Runtime state, PID, and log: `<Install_Path>/var/`

The first start generates a random 48-character controller secret. Read it over
an authenticated SSH session:

```sh
QPKG_ROOT="$(/sbin/getcfg mihomo-qnap Install_Path -f /etc/config/qpkg.conf)"
sed -n 's/^secret: "\(.*\)"/\1/p' "$QPKG_ROOT/var/config.yaml"
```

Enter `http://NAS-IP:9090` and that secret in Zashboard if it is not detected
automatically. Edit `config.yaml` to add subscriptions, proxies, and rules, then
restart the application from App Center. Keep the controller port behind a
trusted LAN/firewall even though it is authenticated.

## Build

Requires QDK 2.5.3+, `curl`, `unzip`, Python 3 with Pillow, and standard archive
tools on an x86_64 Linux build host.

```sh
./scripts/build.sh
./scripts/smoke-test.sh
```

Upstream versions and SHA-256 digests are pinned in `scripts/prepare-assets.sh`.
Generated upstream payloads and QPKG files are excluded from Git.

## Install

Download the `.qpkg` and matching `.md5` file from the
[latest GitHub Release](https://github.com/ng-life/mihomo-qnap/releases/latest),
verify them with `md5sum -c`, and install the QPKG manually in App Center.

## Scope

This initial package targets `x86_64` QTS/QuTS hero and uses the Go 1.23 build
for older-kernel compatibility. It is unsigned and must be installed manually.
NAS install, upgrade, enable/disable, removal, and volume migration still require
validation on physical QNAP hardware.
