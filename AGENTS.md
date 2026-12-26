# AGENTS.md

本文件为在本仓库中协作的 AI 编码代理提供项目结构、构建验证命令以及必须遵守的架构与安全约束。

## 项目概述

`mihomo-qnap` 是面向 `x86_64` QNAP NAS（QTS 4.5.0+ / QuTS hero）的可安装 QPKG 项目，整合了三个核心组件：

1. **配置管理与反代服务（`mihomo-qnap-manager`）**：Rust 编写的静态链接二进制（`src/main.rs`、`src/control.rs`、`src/profiles.rs`、`src/proxy.rs`），默认仅监听 `127.0.0.1:9090`，通过 QNAP QTS 反向代理路径 `/mihomo-qnap/` 对外提供服务；负责托管 MetaCubeXD 前端、实现 `/api/control/*` 管理接口（订阅/YAML/覆写/内核启停与 SSE 日志）以及同源反代 Mihomo Clash REST/WebSocket API（`/clash/*`）。
2. **Mihomo 内核**：来自上游 `MetaCubeX/mihomo` 的静态二进制（Go 1.23 构建以兼容旧版 NAS 内核），默认控制器仅监听 `127.0.0.1:9091`，由管理器自动注入控制器密钥反代访问。
3. **MetaCubeXD 面板**：来自上游 `MetaCubeX/metacubexd` 的官方开源静态前端（构建时使用 `NUXT_APP_BASE_URL='./'` 以兼容子路径代理），部署在 `<Install_Path>/var/ui/`，通过 QTS 代理路径 `http(s)://NAS-HOST:<QTS-PORT>/mihomo-qnap/` 访问。

**核心运行机制**：启动 QPKG 时仅启动 `mihomo-qnap-manager` 并注册 QTS `/mihomo-qnap/` 代理路由；在管理员于 MetaCubeXD 的 Profiles 中导入订阅或创建 YAML 配置并激活（且通过 `mihomo -t` 校验）之前，不会启动 Mihomo 内核。升级自 v1.1.x 时自动迁移旧配置至 `var/private/profiles/`；升级自未带 `source-mode.txt` 标记的 v1.0.x 旧配置时不会自动启动内核。

## 目录与关键文件

- `src/`：Rust 2024 Edition 管理器服务端源码（Axum 0.8 + Tokio + Reqwest `rustls-tls` + `tokio-tungstenite`）：
  - `src/main.rs`：服务入口、纯 QTS 登录鉴权中间件、路径归一化、Mihomo 进程托管、配置规范化与原子回滚、异步 `resume_configured_kernel`（含 10 秒超时与缓存回退）、旧版 `/api/*` 兼容接口及单元测试。
  - `src/geodata.rs`：内置 GeoX 数据库（`geoip.metadb`、`geosite.dat`、`geoip.dat`、`ASN.mmdb`）原子释放、MMDB/DAT 完整性校验、陈旧阴影文件清理、校验失败自愈与安全在线更新（`POST /api/control/geo/update`）。
  - `src/qts_auth.rs`：QTS 同源 `NAS_SID` Cookie 校验器，通过本机回环 `authLogin.cgi`（默认 `58080` 与 `uLinux.conf` 系统端口）核验 `authPassed=1` 且 `isAdmin=1`（30 秒 TTL 缓存）。
  - `src/control.rs`：MetaCubeXD `/api/control/*` 后端接口（内核启停/重启/回滚/恢复、SSE 实时日志、Geo 更新、Profiles CRUD/订阅导入/刷新激活、运行时配置与段落读写）。
  - `src/profiles.rs`：`var/private/profiles/` 私有配置存储、YAML 深度合并覆写、订阅头解析、URL 脱敏与 v1.1.x 自动迁移。
  - `src/proxy.rs`：MetaCubeXD 静态资源服务、动态 `/config.js`（自动计算当前子路径、注入面板令牌并自动绑定 `qnap-mihomo` 端点）以及 `/clash/*` HTTP + WebSocket 同源反代。
- `shared/mihomo-qnap.sh`：严格 POSIX `/bin/sh` 的 QTS 服务生命周期脚本（`start|stop|restart|remove`），负责权限归一化、v1.1.0 运行时文件向 `var/private/` 迁移、探测 QTS 系统端口并传递 `--qts-auth-url`、后台拉起管理器、`/healthz` 就绪检查以及 `/etc/app_proxy.conf` 托管代理块（含 WebSocket/SSE 规则与 `apache_proxy -t` 预检回滚）。
- `qpkg.cfg`：QPKG 元数据（`QPKG_VER`、`QPKG_USE_PROXY="1"`、`QPKG_PROXY_PATH="/mihomo-qnap/"`、`QPKG_DESKTOP_APP="1"` 与 `QDK_DATA_PACKAGE_ADAPTOR`）。
- `package_routines`：QDK 安装与卸载回调脚本，`pkg_post_install` 归一化属主与权限，`PKG_POST_REMOVE` 清理 `/etc/app_proxy.conf` 托管块。
- `build_sign.csv`：QPKG 构建清单配置。
- `icons/`：App Center 图标原图与生成产物（`64x64`、`80x80`、`64x64` 灰态）及版权说明 `ATTRIBUTION.md`。
- `scripts/`：
  - `prepare-assets.sh`：下载并校验固定版本与 SHA-256 的 Mihomo、MetaCubeXD（`compressed-dist.tgz`）、`meta-rules-dat` 四份 GeoX 数据库（`geoip.metadb`、`geosite.dat`、`geoip.dat`、`GeoLite2-ASN.mmdb` -> `ASN.mmdb` 并执行离线 `mihomo -t` 校验）、许可证和官方 Logo，并调用 `render-icons.py` 渲染图标。
  - `build.sh`：完整本地构建、测试、打包与校验流水线。
  - `smoke-test.sh`：端到端冒烟测试（使用本地 mock `authLogin.cgi` 验证纯 QTS `NAS_SID` 鉴权、非管理员 403、无 Basic 弹窗、登出失效、GeoX 释放与受损自愈、离线规则校验、`geo-auto-update` 失败不阻塞运行、MetaCubeXD 页面、`/config.js`、`/api/control/*`、SSE 日志、`/clash/*` HTTP & WebSocket 反代、订阅脱敏、密钥隔离、权限模型与服务启停）。
  - `verify-qpkg.sh`：校验 `.qpkg` 与 `.md5`、载荷属主/权限、必备文件清单（含 `var/geodata/*`）、二进制静态链接与脚本语法。
  - `data-package-adaptor.sh`：QDK 打包阶段由 `qbuild` source 执行，归一化载荷权限为 `0755` 且属主为 `0:0`。
  - `render-icons.py`：使用 Pillow 生成 App Center 所需的 3 个 PNG 图标。
- `.github/workflows/build-release.yml`：CI 构建验证及 `v*` tag 自动发布 GitHub Release 工作流。

## 常用开发、测试与构建命令

### Rust 检查与测试

```bash
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

### 编译静态 musl 管理器二进制

```bash
cargo build --locked --release --target x86_64-unknown-linux-musl
install -m 0755 \
  target/x86_64-unknown-linux-musl/release/mihomo-qnap-manager \
  x86_64/bin/mihomo-qnap-manager
```

### 脚本静态检查（与 CI 一致）

```bash
sh -n shared/mihomo-qnap.sh
bash -n scripts/*.sh
python3 -c 'compile(open("scripts/render-icons.py", encoding="utf-8").read(), "scripts/render-icons.py", "exec")'
```

### 上游资源准备、冒烟测试与完整 QPKG 构建

需要 `x86_64` Linux 环境，预装 QDK 2.5.3+、`fakeroot`、`file`、`musl-tools`、`curl`、Python 3 + Pillow 以及 Rust `x86_64-unknown-linux-musl` target：

```bash
./scripts/prepare-assets.sh
./scripts/smoke-test.sh
./scripts/build.sh
./scripts/verify-qpkg.sh build/mihomo-qnap_<QPKG_VER>_x86_64.qpkg
```

## 架构与安全约束（修改代码时务必遵守）

### 1. QTS 兼容性、代理路由与进程管理
- `shared/mihomo-qnap.sh` 和 `scripts/data-package-adaptor.sh` 必须保持严格 POSIX `/bin/sh` 兼容，禁止使用 Bash 扩展语法。
- **严禁使用 `nohup`**：QTS 不保证提供独立的 `nohup` 命令，CI 会显式扫描 `shared/*.sh` 和 `scripts/*.sh` 并拒绝任何 `nohup` 调用。后台启动必须通过 `</dev/null >>"$LOG_FILE" 2>&1 &` 实现。
- `qpkg.cfg` 中的 `QPKG_PROXY_PATH="/mihomo-qnap/"` 必须保留尾部 `/`，避免 QTS 写入 `/etc/app_proxy.conf` 时产生 `//` 路径 404；同时管理器保留前导双斜杠归一化中间件兜底。
- 对 `/etc/app_proxy.conf` 的修改必须先经 `apache_proxy -t` 校验并在失败时自动回滚，绝不能破坏 QTS 管理后台。
- `x86_64/bin/mihomo` 与 `x86_64/bin/mihomo-qnap-manager` 必须均为**静态链接**，CI 和 `verify-qpkg.sh` 会通过 `ldd` 强制校验。
- `shared/mihomo-qnap.sh` 通过校验 `/proc/$PID/exe` 是否指向 `$MANAGER` 来防止 PID 复用误杀；管理器启动 Mihomo 子进程时设置 `PR_SET_PDEATHSIG(SIGTERM)` 与 `kill_on_drop(true)`，并轮询本地控制器 `/version` 确认就绪（15 秒超时）。

### 2. 权限模型与打包载荷规范
- 打包时必须通过 `fakeroot qbuild --build-arch x86_64 --strict` 执行，由 `scripts/data-package-adaptor.sh` 确保载荷中所有目录与文件属主均为 `0:0`、权限均为 `0755`（`verify-qpkg.sh` 会严格检查）。
- 禁止在打包目录中放置 `.gitkeep` 占位文件（`verify-qpkg.sh` 会显式失败）。
- 所有运行时敏感状态必须保存在 `<Install_Path>/var/private/`（目录 `0700`，文件 `0600`），包括：`controller-secret.txt`、`panel-token.txt`、`bundled-geodata.sha256`、`config.yaml`、`config.yaml.bak`、`source-mode.txt`、`source-url.txt`、`profiles/`、`manager.pid`、`kernel.pid`、`manager.log`、`kernel.log`。`<Install_Path>/var/` 保持 `0755` 以存放 MetaCubeXD 静态资源 `var/ui/` 与内置 Geo 数据库 `var/geodata/`（及释放后的运行期数据库文件）。

### 3. 认证、CSRF 与凭据隔离
- 除 `/healthz` 外，所有页面、静态资源、`/config.js`、`/api/status`、`/api/config/*`、`/api/restart`、`/api/control/*` 与 `/clash/*` 均须通过纯 QTS 管理员会话校验（`NAS_SID` Cookie 经本机回环 `authLogin.cgi` 核验 `authPassed=1` 且 `isAdmin=1`，按 `sid` 缓存 30 秒）；未登录返回 `401`（浏览器 HTML 请求返回中文提示页，**绝不**返回 `WWW-Authenticate: Basic`），非管理员返回 `403`。
- `/api/control/*` 与 `/clash/*` 在通过 QTS 管理员 `NAS_SID` 校验的基础上，还须校验 `panel-token.txt`（仅由受 `NAS_SID` + `Cross-Origin-Resource-Policy: same-origin` + `Cache-Control: no-store` 保护的 `/config.js` 注入浏览器，使用 `subtle::ConstantTimeEq` 常量时间比对，以 `Bearer` 或 SSE/WS `?token=` 传递）防 CSRF 与 CSWSH；直接调用变更接口时若未带 `panel-token`，须携带 `X-Mihomo-QNAP: 1`（WebSocket 强制要求 `panel-token`）。
- `controller-secret.txt` **绝不能**由任何 HTTP 接口返回（包括 `/api/status`、`/config.js`、`/api/control/kernel/status`、`/api/control/config/runtime`）；由 `/clash/*` 反代层在服务端透明注入。
- 订阅 URL 中的查询参数/凭据在 `/api/control/profiles` 返回中必须脱敏（`?***`），`/api/status` 绝不返回订阅 URL。
- `normalize_config` 必须强制覆写用户配置中的 `external-controller`、`external-ui` 和 `secret`，确保控制器仅监听受控地址且始终鉴权。
- 配置内容与远程下载严格限制为不超过 8 MiB 的 UTF-8 文本；订阅 URL 仅允许 `http`/`https` 且必须包含主机名。

### 4. 配置原子更新、Geo 自愈与回滚
- 所有配置更新、Profile 激活与内核启停操作通过 `apply_lock` 串行化。
- 内置 GeoX 数据库必须通过临时文件 + `rename` 原子释放（避免破坏 `mmap`），并在 `mihomo -t` 报告 Geo 错误时自动强制恢复重试一次；在线更新 Geo 失败不得覆盖现有可用文件，也不得阻塞启动。
- 新配置必须先写入私有候选文件并通过 `mihomo -t` 校验；替换文件或重启内核失败时，必须回滚 `config.yaml`、`source-mode.txt`、`source-url.txt` 与 `active_id`，并尝试恢复原内核运行。

### 5. 版本管理与 Git 产物约定
- 发布新版本时，须同步更新 `qpkg.cfg` 中的 `QPKG_VER` 与 `Cargo.toml`（及 `Cargo.lock`）中的 `version`，且发布 Tag 必须为 `v<QPKG_VER>`（CI 会强制校验一致）。
- 上游依赖版本与 SHA-256 校验和集中固定在 `scripts/prepare-assets.sh`（QDK 版本与校验和固定在 `.github/workflows/build-release.yml`）；升级上游组件时必须同步更新校验和。
- 上游下载产物和构建输出（`build/`、`target/`、`shared/var/ui/`、`shared/var/geodata/`、`shared/licenses/*`、`x86_64/bin/*`、`*.qpkg`、`*.qpkg.md5`）均在 `.gitignore` 中忽略，不要提交到仓库。
- 面向用户的 API 错误消息统一使用简体中文。
