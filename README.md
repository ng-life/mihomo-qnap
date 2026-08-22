# Mihomo for QNAP

[![Build x86_64 QPKG](https://github.com/ng-life/mihomo-qnap/actions/workflows/build-release.yml/badge.svg)](https://github.com/ng-life/mihomo-qnap/actions/workflows/build-release.yml)

An installable QPKG for x86_64 QNAP NAS devices. It packages the official
[Mihomo](https://github.com/MetaCubeX/mihomo) proxy kernel and
[Zashboard](https://github.com/Zephyruso/zashboard).

## Configuration flow

Starting the QPKG launches only the authenticated configuration manager on
`http://NAS-IP:9090/`. Mihomo does not start until an administrator either:

- pastes a complete Mihomo/Clash YAML configuration; or
- supplies an HTTP/HTTPS subscription URL that returns Clash YAML.

The manager downloads (when applicable), parses, normalizes, and runs
`mihomo -t` against a private candidate file before replacing the active
configuration. A failed update keeps or restores the previous working config.
On upgrade from 1.0.x, an old unmarked auto-generated config is not started;
submit the desired text or URL explicitly in the manager.

The first manager start generates separate random management and controller
credentials. Read them over an authenticated SSH session:

```sh
QPKG_ROOT="$(/sbin/getcfg mihomo-qnap Install_Path -f /etc/config/qpkg.conf)"
sudo cat "$QPKG_ROOT/var/private/admin-auth.txt"
sudo cat "$QPKG_ROOT/var/private/controller-secret.txt"
```

Use `admin-auth.txt` for the manager's browser HTTP Basic prompt. After a valid
configuration starts, Zashboard is available at `http://NAS-IP:9091/ui/`; enter
`http://NAS-IP:9091` and `controller-secret.txt` when prompted. The manager
overrides the submitted controller address, UI path, and controller secret to
keep those QPKG endpoints consistent and authenticated.

Configuration, source metadata, credentials, logs, and PIDs are stored under
`<Install_Path>/var/` with private permissions. A stored subscription URL is
never returned by the status API because it may contain a token. Keep ports
9090 and 9091 behind a trusted LAN/firewall.

## Build

Requires QDK 2.5.3+, Rust with the `x86_64-unknown-linux-musl` target,
`musl-tools`, `curl`, `unzip`, Python 3 with Pillow, and standard archive tools
on an x86_64 Linux build host.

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
