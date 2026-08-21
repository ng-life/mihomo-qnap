#!/bin/sh

CONF="${QPKG_CONF_OVERRIDE:-/etc/config/qpkg.conf}"
QPKG_NAME="mihomo-qnap"
if [ -n "${QPKG_ROOT_OVERRIDE:-}" ]; then
    QPKG_ROOT="$QPKG_ROOT_OVERRIDE"
else
    QPKG_ROOT="$(/sbin/getcfg "$QPKG_NAME" Install_Path -f "$CONF")"
fi
DATA_DIR="$QPKG_ROOT/var"
PID_FILE="$DATA_DIR/mihomo.pid"
LOG_FILE="$DATA_DIR/mihomo.log"
CONFIG_FILE="${MIHOMO_CONFIG_OVERRIDE:-$DATA_DIR/config.yaml}"
MIHOMO="$QPKG_ROOT/bin/mihomo"
HEALTH_URL="${MIHOMO_HEALTH_URL_OVERRIDE:-http://127.0.0.1:9090/ui/}"
MIXED_PORT="${MIHOMO_MIXED_PORT_OVERRIDE:-7890}"
CONTROLLER_BIND="${MIHOMO_CONTROLLER_BIND_OVERRIDE:-0.0.0.0:9090}"
export QNAP_QPKG="$QPKG_NAME"

read_pid() {
    [ -f "$PID_FILE" ] || return 1
    MIHOMO_PID="$(cat "$PID_FILE" 2>/dev/null)"
    case "$MIHOMO_PID" in
      ''|*[!0-9]*) return 1 ;;
    esac
}

identity_matches() {
    read_pid || return 1
    [ -e "/proc/$MIHOMO_PID/exe" ] || return 1
    RUNNING_EXE="$(readlink "/proc/$MIHOMO_PID/exe" 2>/dev/null)" || return 1
    [ "$RUNNING_EXE" = "$MIHOMO" ]
}

is_running() {
    identity_matches && kill -0 "$MIHOMO_PID" 2>/dev/null
}

create_default_config() {
    [ -f "$CONFIG_FILE" ] && return 0
    SECRET="$(od -An -N24 -tx1 /dev/urandom 2>/dev/null | tr -d ' \n')"
    [ "${#SECRET}" -eq 48 ] || {
        echo "Unable to generate the controller secret."
        return 1
    }
    umask 077
    cat >"$CONFIG_FILE.tmp" <<EOF
mixed-port: $MIXED_PORT
allow-lan: true
bind-address: "*"
mode: rule
log-level: info
ipv6: false
external-controller: $CONTROLLER_BIND
external-ui: '$DATA_DIR/ui'
secret: "$SECRET"
proxies: []
proxy-groups: []
rules:
  - MATCH,DIRECT
EOF
    chmod 600 "$CONFIG_FILE.tmp"
    mv "$CONFIG_FILE.tmp" "$CONFIG_FILE"
}

health_ready() {
    if command -v wget >/dev/null 2>&1; then
        wget -q -T 2 -O /dev/null "$HEALTH_URL" 2>/dev/null
    elif command -v curl >/dev/null 2>&1; then
        curl -fsS --max-time 2 -o /dev/null "$HEALTH_URL" 2>/dev/null
    else
        return 1
    fi
}

start_service() {
    if is_running; then
        echo "$QPKG_NAME is already running."
        return 0
    fi
    mkdir -p "$DATA_DIR"
    chmod 700 "$DATA_DIR"
    [ -x "$MIHOMO" ] || {
        echo "Mihomo executable is missing."
        return 1
    }
    [ -f "$DATA_DIR/ui/index.html" ] || {
        echo "Zashboard files are missing."
        return 1
    }
    create_default_config || return 1
    "$MIHOMO" -t -d "$DATA_DIR" -f "$CONFIG_FILE" >>"$LOG_FILE" 2>&1 || {
        echo "Mihomo configuration is invalid; see $LOG_FILE."
        return 1
    }
    nohup "$MIHOMO" -d "$DATA_DIR" -f "$CONFIG_FILE" >>"$LOG_FILE" 2>&1 &
    MIHOMO_PID=$!
    echo "$MIHOMO_PID" >"$PID_FILE"
    chmod 600 "$PID_FILE"
    COUNT=0
    while [ "$COUNT" -lt 15 ]; do
        if ! identity_matches || ! kill -0 "$MIHOMO_PID" 2>/dev/null; then
            break
        fi
        if health_ready; then
            echo "$QPKG_NAME started with PID $MIHOMO_PID."
            return 0
        fi
        sleep 1
        COUNT=$((COUNT + 1))
    done
    if identity_matches; then
        kill "$MIHOMO_PID" 2>/dev/null || true
    fi
    rm -f "$PID_FILE"
    echo "$QPKG_NAME failed readiness check; see $LOG_FILE."
    return 1
}

stop_service() {
    if ! is_running; then
        rm -f "$PID_FILE"
        echo "$QPKG_NAME is not running."
        return 0
    fi
    kill "$MIHOMO_PID" 2>/dev/null || true
    COUNT=0
    while kill -0 "$MIHOMO_PID" 2>/dev/null && [ "$COUNT" -lt 15 ]; do
        sleep 1
        COUNT=$((COUNT + 1))
    done
    if identity_matches && kill -0 "$MIHOMO_PID" 2>/dev/null; then
        kill -9 "$MIHOMO_PID" 2>/dev/null || true
    fi
    rm -f "$PID_FILE"
    echo "$QPKG_NAME stopped."
}

case "$1" in
  start)
    if [ -n "${MIHOMO_ENABLE_OVERRIDE:-}" ]; then
        ENABLED="$MIHOMO_ENABLE_OVERRIDE"
    else
        ENABLED="$(/sbin/getcfg "$QPKG_NAME" Enable -u -d FALSE -f "$CONF")"
    fi
    if [ "$ENABLED" != "TRUE" ]; then
        echo "$QPKG_NAME is disabled."
        exit 1
    fi
    start_service
    exit $?
    ;;
  stop)
    stop_service
    exit $?
    ;;
  restart)
    "$0" stop || exit $?
    "$0" start
    exit $?
    ;;
  remove)
    stop_service
    exit $?
    ;;
  *)
    echo "Usage: $0 {start|stop|restart|remove}"
    exit 1
esac
