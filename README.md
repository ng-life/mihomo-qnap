# Mihomo for QNAP

[![Build x86_64 QPKG](https://github.com/ng-life/mihomo-qnap/actions/workflows/build-release.yml/badge.svg)](https://github.com/ng-life/mihomo-qnap/actions/workflows/build-release.yml)

面向 `x86_64` QNAP NAS（QTS 4.5.0+ / QuTS hero）的可安装 QPKG 套件，整合了官方 [Mihomo](https://github.com/MetaCubeX/mihomo) 代理内核与官方 [MetaCubeXD](https://github.com/MetaCubeX/metacubexd) Web 管理面板，并通过 QNAP QTS 内置反向代理统一访问。

## 核心特性

- **一体化开源管理面板**：内置官方 MetaCubeXD，支持远程订阅导入与刷新、本地 YAML 编辑、YAML 合并覆写、节点测速切换、连接与规则监控、实时内核日志以及内核启停/重启/一键回滚。
- **走 QNAP QTS 代理访问**：通过 `QPKG_USE_PROXY` 与 `/mihomo-qnap/` 路径接入 QTS HTTP/HTTPS 端口、桌面 App 窗口与 myQNAPcloud，管理服务（`127.0.0.1:9090`）与 Mihomo 控制器（`127.0.0.1:9091`）均不直接对外暴露端口。
- **单次认证、免填密钥**：保留独立的 HTTP Basic 管理员认证；所有 Clash REST API 与 WebSocket 实时流量/日志均通过 `/mihomo-qnap/clash/` 同源反代并由服务端自动注入控制器密钥，无需在前端二次输入 `secret`。
- **安全校验与原子回滚**：安装启动后默认只运行管理服务，不自动启动未配置的内核；每次应用配置前均使用 `mihomo -t` 校验，校验或启动失败时自动保留/回滚至上一版可用配置。

## 环境要求

- **设备架构**：`x86_64`（Intel / AMD 处理器）QNAP NAS
- **系统版本**：QTS 4.5.0 及以上，或 QuTS hero（内核采用 Go 1.23 构建以兼容旧版 Linux 内核）

## 安装步骤

1. **下载安装包**

   前往 [GitHub Releases](https://github.com/ng-life/mihomo-qnap/releases/latest) 下载对应版本的安装包与校验文件：
   - `mihomo-qnap_<版本>_x86_64.qpkg`
   - `mihomo-qnap_<版本>_x86_64.qpkg.md5`

2. **校验文件完整性（可选）**

   ```sh
   md5sum -c mihomo-qnap_<版本>_x86_64.qpkg.md5
   ```

3. **在 QTS App Center 手动安装**

   由于本套件为社区未签名 QPKG，请先在 QTS 后台完成以下操作：
   - 打开 **App Center** -> 点击右上角 **设置（齿轮图标）** -> **常规** -> 勾选 **「允许在没有有效数字签名的情况下安装应用程序」** 并保存。
   - 点击 **App Center** 右上角 **「手动安装」**，选择下载好的 `.qpkg` 文件并按提示完成安装。

## 首次使用说明

### 1. 获取管理员登录凭据

首次启动时，管理器会自动生成随机的 HTTP Basic 管理员账号密码，并仅以 `0600` 权限保存在私有目录中。请通过 SSH 登录 NAS 查看：

```sh
QPKG_ROOT="$(/sbin/getcfg mihomo-qnap Install_Path -f /etc/config/qpkg.conf)"
sudo cat "$QPKG_ROOT/var/private/admin-auth.txt"
```

输出格式为 `admin:<随机密码>`。

### 2. 打开 MetaCubeXD 管理页面

任选以下任一方式访问（均走 QNAP QTS 代理路径 `/mihomo-qnap/`）：

- 在 **QTS 桌面** 或 **App Center** 中直接点击 **Mihomo** 图标打开；
- 在浏览器访问 `http://<NAS-IP>:<QTS端口>/mihomo-qnap/` 或 `https://<NAS域名>:<HTTPS端口>/mihomo-qnap/`（支持 myQNAPcloud）。

在浏览器弹出的认证框中输入 `admin-auth.txt` 中的用户名与密码即可进入面板。进入后无需手动配置后端地址或输入控制器密钥，面板会自动绑定当前域名下的同源代理端点。

### 3. 导入配置并启动 Mihomo 内核

首次安装后尚未配置时，面板会自动跳转到 **配置（Profiles）** 页面，此时 Mihomo 内核处于停止状态：

- **导入订阅 URL（推荐）**：点击导入远程订阅，粘贴支持 Clash/Mihomo YAML 的 `http`/`https` 订阅链接，保存后点击 **激活**。
- **手动粘贴 YAML**：新建本地配置，粘贴完整 Mihomo YAML 配置后保存并点击 **激活**。

激活时后端会自动合并已启用的 YAML 覆写、强制规范化控制器设置并执行 `mihomo -t` 校验；校验通过后即启动 Mihomo 内核。

### 4. 客户端代理与日常管理

- **日常管理**：在 MetaCubeXD 中可切换代理节点、延迟测速、查看实时流量/连接/规则、查看内核实时日志、执行订阅刷新与激活，或在配置出错时使用 **回滚（Rollback）** 恢复上一版可用配置。
- **局域网设备使用代理**：确保激活的 YAML 配置中包含所需代理端口与局域网访问设置（例如 `mixed-port: 7893`、`allow-lan: true`），然后在客户端设备将 HTTP / SOCKS5 代理指向 `<NAS-IP>:<mixed-port>` 即可。

## 升级与卸载

- **从 `v1.1.x` 升级**：直接在 App Center 手动覆盖安装新版 `.qpkg`，原有配置与订阅会自动迁移到 `var/private/profiles/`。
- **从 `v1.0.x` 升级**：未带来源标记的旧自动生成配置不会自动启动内核，请在面板中重新导入配置并激活。
- **卸载**：在 App Center 中移除即可；卸载过程会停止服务并自动清理 `/etc/app_proxy.conf` 中的托管代理规则。

## 目录与安全说明

所有敏感状态文件均保存在 `<Install_Path>/var/private/`（目录权限 `0700`，文件权限 `0600`）：

- `admin-auth.txt`：管理页 HTTP Basic 登录凭据
- `controller-secret.txt`：Mihomo 控制器密钥（仅服务端反代注入，不通过任何 HTTP API 暴露）
- `panel-token.txt`：面板内部令牌（仅通过受 Basic Auth 保护的 `/config.js` 下发）
- `profiles/`：多配置索引、本地/订阅配置与 YAML 合并覆写文件
- `config.yaml` / `config.yaml.bak`：当前运行配置与上一版备份
- `manager.log` / `kernel.log`：管理器与 Mihomo 内核日志

## 常见问题排查

- **查看运行状态与日志（SSH）**：

  ```sh
  QPKG_ROOT="$(/sbin/getcfg mihomo-qnap Install_Path -f /etc/config/qpkg.conf)"
  sudo tail -n 100 "$QPKG_ROOT/var/private/manager.log"
  sudo tail -n 100 "$QPKG_ROOT/var/private/kernel.log"
  ```

- **手动重启服务（SSH）**：

  ```sh
  sudo /etc/init.d/mihomo-qnap.sh restart
  ```

- **访问 `/mihomo-qnap/` 返回 404 或 503**：
  1. 确认在 App Center 中 **Mihomo** 已处于启用状态；
  2. 执行 `sudo /etc/init.d/mihomo-qnap.sh restart` 重新注册 `/etc/app_proxy.conf` 代理块并平滑重载 QTS Apache；
  3. 检查 `grep -n mihomo-qnap /etc/app_proxy.conf` 是否存在代理规则。

## 本地构建

在 `x86_64` Linux 构建机上需准备 QDK 2.5.3+、Rust（含 `x86_64-unknown-linux-musl` target）、`musl-tools`、`fakeroot`、`curl`、`file`、`tar` 及 Python 3 + Pillow：

```sh
./scripts/build.sh
./scripts/smoke-test.sh
```

上游组件版本与 SHA-256 校验和集中固定在 `scripts/prepare-assets.sh`，生成的上游产物与 `.qpkg` 文件已配置在 `.gitignore` 中。

## 说明

本套件目前针对 `x86_64` QTS / QuTS hero 构建，未进行官方数字签名；在物理 QNAP 设备上的安装、升级、启停、卸载及卷迁移行为建议结合自身固件版本实测确认。
