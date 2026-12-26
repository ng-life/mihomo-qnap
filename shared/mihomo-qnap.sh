#!/bin/sh

CONF="${QPKG_CONF_OVERRIDE:-/etc/config/qpkg.conf}"
QPKG_NAME="mihomo-qnap"
if [ -n "${QPKG_ROOT_OVERRIDE:-}" ]; then
    QPKG_ROOT="$QPKG_ROOT_OVERRIDE"
else
    QPKG_ROOT="$(/sbin/getcfg "$QPKG_NAME" Install_Path -f "$CONF")"
fi
DATA_DIR="$QPKG_ROOT/var"
PRIVATE_DIR="$DATA_DIR/private"
PID_FILE="$PRIVATE_DIR/manager.pid"
LOG_FILE="$PRIVATE_DIR/manager.log"
MANAGER="$QPKG_ROOT/bin/mihomo-qnap-manager"
MIHOMO="$QPKG_ROOT/bin/mihomo"
MANAGER_LISTEN="${MIHOMO_MANAGER_LISTEN_OVERRIDE:-127.0.0.1:9090}"
CONTROLLER_LISTEN="${MIHOMO_CONTROLLER_LISTEN_OVERRIDE:-127.0.0.1:9091}"
HEALTH_URL="${MIHOMO_HEALTH_URL_OVERRIDE:-http://127.0.0.1:9090/healthz}"
APP_PROXY_CONF="/etc/app_proxy.conf"
PANEL_PROXY="/usr/local/apache/bin/apache_proxy"
PANEL_PROXYS="/usr/local/apache/bin/apache_proxys"
PANEL_CONF="/etc/apache-sys-proxy.conf"
PANEL_CONF_SSL="/etc/apache-sys-proxy-ssl.conf"
PROXY_BEGIN="# >>> mihomo-qnap >>>"
PROXY_END="# <<< mihomo-qnap <<<"
export QNAP_QPKG="$QPKG_NAME"

read_manager_pid() {
    [ -f "$PID_FILE" ] || return 1
    MANAGER_PID="$(cat "$PID_FILE" 2>/dev/null)"
    case "$MANAGER_PID" in
      ''|*[!0-9]*) return 1 ;;
    esac
}

manager_identity_matches() {
    read_manager_pid || return 1
    [ -e "/proc/$MANAGER_PID/exe" ] || return 1
    RUNNING_EXE="$(readlink "/proc/$MANAGER_PID/exe" 2>/dev/null)" || return 1
    [ "$RUNNING_EXE" = "$MANAGER" ]
}

is_running() {
    manager_identity_matches && kill -0 "$MANAGER_PID" 2>/dev/null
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

reload_qts_proxy() {
    [ -x "$PANEL_PROXY" ] && "$PANEL_PROXY" -k graceful -f "$PANEL_CONF" >/dev/null 2>&1 || true
    [ -x "$PANEL_PROXYS" ] && "$PANEL_PROXYS" -k graceful -f "$PANEL_CONF_SSL" >/dev/null 2>&1 || true
}

strip_qts_proxy_block() {
    [ -f "$APP_PROXY_CONF" ] || return 0
    sed -i "/^# >>> mihomo-qnap >>>/,/^# <<< mihomo-qnap <<</d" "$APP_PROXY_CONF" 2>/dev/null || true
    sed -i '/^[[:space:]]*ProxyPass[[:space:]]\+"\{0,1\}\/mihomo-qnap"\{0,1\}[[:space:]]/d' "$APP_PROXY_CONF" 2>/dev/null || true
}

write_qts_proxy_full() {
    _port="$1"
    cat >>"$APP_PROXY_CONF" <<EOF
$PROXY_BEGIN
RewriteEngine On
RewriteRule ^/mihomo-qnap\$ /mihomo-qnap/ [R=302,L]
RewriteCond %{HTTP:Upgrade} =websocket [NC]
RewriteCond %{HTTP:Connection} upgrade [NC]
RewriteRule ^/mihomo-qnap/(.*)\$ ws://127.0.0.1:${_port}/\$1 [P,L]
ProxyPass /mihomo-qnap/api/control/kernel/logs http://127.0.0.1:${_port}/api/control/kernel/logs retry=0 timeout=86400 flushpackets=on
ProxyPass /mihomo-qnap/ http://127.0.0.1:${_port}/ retry=0
ProxyPassReverse /mihomo-qnap/ http://127.0.0.1:${_port}/
$PROXY_END
EOF
}

write_qts_proxy_basic() {
    _port="$1"
    cat >>"$APP_PROXY_CONF" <<EOF
$PROXY_BEGIN
RewriteEngine On
RewriteRule ^/mihomo-qnap\$ /mihomo-qnap/ [R=302,L]
ProxyPass /mihomo-qnap/ http://127.0.0.1:${_port}/ retry=0
ProxyPassReverse /mihomo-qnap/ http://127.0.0.1:${_port}/
$PROXY_END
EOF
}

install_qts_proxy() {
    [ -z "${QPKG_ROOT_OVERRIDE:-}" ] || return 0
    [ "$(id -u 2>/dev/null)" = "0" ] || return 0
    [ -x "$PANEL_PROXY" ] || return 0
    _port="${MANAGER_LISTEN##*:}"
    case "$_port" in
      ''|*[!0-9]*) _port="9090" ;;
    esac
    [ -f "$APP_PROXY_CONF" ] || { : >"$APP_PROXY_CONF" && chmod 0644 "$APP_PROXY_CONF"; }
    cp -p "$APP_PROXY_CONF" "$APP_PROXY_CONF.mihomobak" 2>/dev/null || return 0
    strip_qts_proxy_block
    write_qts_proxy_full "$_port"
    if "$PANEL_PROXY" -t -f "$PANEL_CONF" >/dev/null 2>&1; then
        rm -f "$APP_PROXY_CONF.mihomobak"
        reload_qts_proxy
        return 0
    fi
    cp -p "$APP_PROXY_CONF.mihomobak" "$APP_PROXY_CONF" 2>/dev/null || true
    strip_qts_proxy_block
    write_qts_proxy_basic "$_port"
    if "$PANEL_PROXY" -t -f "$PANEL_CONF" >/dev/null 2>&1; then
        rm -f "$APP_PROXY_CONF.mihomobak"
        reload_qts_proxy
        return 0
    fi
    mv -f "$APP_PROXY_CONF.mihomobak" "$APP_PROXY_CONF" 2>/dev/null || true
    return 0
}

remove_qts_proxy() {
    [ -z "${QPKG_ROOT_OVERRIDE:-}" ] || return 0
    [ "$(id -u 2>/dev/null)" = "0" ] || return 0
    [ -f "$APP_PROXY_CONF" ] || return 0
    strip_qts_proxy_block
    reload_qts_proxy
}

start_service() {
    if is_running; then
        install_qts_proxy
        echo "$QPKG_NAME is already running."
        return 0
    fi
    mkdir -p "$DATA_DIR" "$PRIVATE_DIR"
    chmod 755 "$DATA_DIR"
    chmod 700 "$PRIVATE_DIR"
    if [ "$(id -u 2>/dev/null)" = "0" ]; then
        chown -R 0:0 "$QPKG_ROOT" 2>/dev/null || true
    fi
    # v1.1.0 stored runtime state directly in var/. Preserve it on upgrade,
    # while moving it behind a private directory.
    for runtime_file in admin-auth.txt config.yaml controller-secret.txt kernel.log kernel.pid manager.log manager.pid panel-token.txt source-mode.txt source-url.txt; do
        if [ -e "$DATA_DIR/$runtime_file" ] && [ ! -e "$PRIVATE_DIR/$runtime_file" ]; then
            mv "$DATA_DIR/$runtime_file" "$PRIVATE_DIR/$runtime_file" || return 1
        fi
    done
    find "$PRIVATE_DIR" -type d -exec chmod 700 {} \; 2>/dev/null || true
    find "$PRIVATE_DIR" -type f -exec chmod 600 {} \; 2>/dev/null || true
    [ -x "$MANAGER" ] && [ -x "$MIHOMO" ] || {
        echo "Required executable is missing."
        return 1
    }
    [ -f "$DATA_DIR/ui/index.html" ] || {
        echo "MetaCubeXD files are missing."
        return 1
    }
    QTS_AUTH_URLS="${MIHOMO_QTS_AUTH_URL_OVERRIDE:-}"
    if [ -z "$QTS_AUTH_URLS" ]; then
        QTS_WEB_PORT="8080"
        if [ -x /sbin/getcfg ] && [ -f /etc/config/uLinux.conf ]; then
            _cfg_port="$(/sbin/getcfg System 'Web Access Port' -d 8080 -f /etc/config/uLinux.conf 2>/dev/null)"
            case "$_cfg_port" in
              ''|*[!0-9]*) ;;
              *) QTS_WEB_PORT="$_cfg_port" ;;
            esac
        fi
        QTS_AUTH_URLS="http://127.0.0.1:58080/cgi-bin/authLogin.cgi,http://127.0.0.1:${QTS_WEB_PORT}/cgi-bin/authLogin.cgi"
    fi
    umask 077
    # QTS does not guarantee a standalone nohup command. App Center invokes
    # this non-interactively, so detach stdin and background the manager.
    "$MANAGER" \
        --data-dir "$DATA_DIR" \
        --private-dir "$PRIVATE_DIR" \
        --mihomo "$MIHOMO" \
        --ui-dir "$DATA_DIR/ui" \
        --listen "$MANAGER_LISTEN" \
        --controller-listen "$CONTROLLER_LISTEN" \
        --qts-auth-url "$QTS_AUTH_URLS" \
        </dev/null >>"$LOG_FILE" 2>&1 &
    MANAGER_PID=$!
    echo "$MANAGER_PID" >"$PID_FILE"
    chmod 600 "$PID_FILE" "$LOG_FILE" 2>/dev/null || true
    COUNT=0
    while [ "$COUNT" -lt 15 ]; do
        if ! kill -0 "$MANAGER_PID" 2>/dev/null; then
            break
        fi
        if manager_identity_matches && health_ready; then
            install_qts_proxy
            echo "$QPKG_NAME manager started with PID $MANAGER_PID."
            return 0
        fi
        sleep 1
        COUNT=$((COUNT + 1))
    done
    if manager_identity_matches; then
        kill "$MANAGER_PID" 2>/dev/null || true
    fi
    rm -f "$PID_FILE"
    echo "$QPKG_NAME manager failed readiness check; see $LOG_FILE."
    return 1
}

stop_service() {
    remove_qts_proxy
    if ! is_running; then
        rm -f "$PID_FILE"
        echo "$QPKG_NAME is not running."
        return 0
    fi
    kill "$MANAGER_PID" 2>/dev/null || true
    COUNT=0
    while kill -0 "$MANAGER_PID" 2>/dev/null && [ "$COUNT" -lt 15 ]; do
        sleep 1
        COUNT=$((COUNT + 1))
    done
    if manager_identity_matches && kill -0 "$MANAGER_PID" 2>/dev/null; then
        kill -9 "$MANAGER_PID" 2>/dev/null || true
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
