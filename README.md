# PolyFrame Player（聚影播放器）

Windows 桌面端视频播放器：**多源镜像聚合 + 自动分片 + 多线程并行加载 + 边下边播**。

桌面端使用 Tauri 2、Vue 3、TypeScript、Arco Design Vue 和 Pinia。独立的 Rust 进程 `pf-core.exe` 负责下载、解析、本地代理、libmpv 播放和 SQLite 存储。Tauri 通过本地 TCP 上的 JSON-RPC 与内核通信，渲染层通过 Tauri 命令和事件与桌面壳交互。

> ⚠️ 本项目**仅用于技术研究与个人学习**，不提供、不存储、不分发任何音视频内容。
> 程序本身不含内容资源，所聚合的第三方源站由其运营方负责。请在遵守当地法律法规的前提下使用。

---

## 架构

```
┌─────────────── Tauri 2 桌面壳 ────────────────┐
│  window / 更新 / 日志                         │
│        │ Tauri 命令和事件                     │
│        ▼                                       │
│  WebView2: Vue 3 + Arco Design + Pinia        │
└───────────────┬────────────────────────────────┘
                │  JSON-RPC over TCP (PF_AUTH token)
                ▼
        ┌───────────────┐
        │  pf-core.exe  │  进程编排、任务表、缓存、RPC 路由
        └───┬───────┬───┘
            │       │
   ┌────────┴──┐  ┌─┴────────────┐
   │ pf-engine │  │ pf-parser    │  ...
   └───────────┘  └──────────────┘
```

| 组件 | 位置 | 职责 |
|---|---|---|
| `pf-core` | `apps/core/crates/pf-core` | RPC 服务端、任务生命周期、设置与历史、聚合搜索 |
| `pf-engine` | `apps/core/crates/pf-engine` | 分片下载调度、连接池、断点续存、缓存与清理 |
| `pf-parser` | `apps/core/crates/pf-parser` | CMS 采集站协议、页面提取、直链识别 |
| `pf-proxy` | `apps/core/crates/pf-proxy` | 内核进程内的本地 HTTP 代理，为播放器提供分片和直通流 |
| `pf-mpv` | `apps/core/crates/pf-mpv` | libmpv 内核绑定与子窗口管理 |
| `pf-danmaku` | `apps/core/crates/pf-danmaku` | 弹幕协议、ASS 渲染、轨道调度 |
| `pf-netdisk` | `apps/core/crates/pf-netdisk` | 网盘 Provider（阿里云盘 / 百度网盘等）授权与直链 |
| `pf-magnet` | `apps/core/crates/pf-magnet` | 磁力链接解析 |
| `desktop` | `apps/desktop` | Tauri 桌面壳、更新管理和 Vue 3 界面 |
| `shared` | `packages/shared` | RPC 协议与领域模型的跨端类型 |

三档缓存策略：纯在线不落盘 / 边下边播 / 预缓存 N 集，配合 TTL 与容量 LRU 清理。

## 环境要求

- Windows 10/11 x64
- Microsoft Edge WebView2 Runtime（Windows 11 通常已预装）
- Node.js 20.19+（20.x）或 22.12+，pnpm 9+
- Rust stable（MSVC toolchain）
- Visual Studio 2022 Build Tools（C++ 桌面开发负载）
- libmpv 二进制（见下节，不入库）

## 构建

### 1. 依赖

```bash
pnpm install
```

### 2. 放置 libmpv

`apps/core/vendor/mpv/libmpv-2.dll`（约 117 MB）与导入库 `libmpv.dll.a` 因体积原因不入库。
从 [mpv-player-windows](https://sourceforge.net/projects/mpv-player-windows/files/libmpv/) 下载与
`apps/core/vendor/mpv/include/mpv/` 头文件版本匹配的 x86_64 构建，放入该目录即可。

### 2.1 可选：随包分发 yt-dlp

站点提取兜底依赖 yt-dlp（页面抓不到 m3u8/mpd/mp4 时调用）。把 `yt-dlp.exe` 放到
`apps/core/vendor/ytdlp/yt-dlp.exe`（不入库），`pnpm dist` 会自动打进 `resources/pf-core/yt-dlp.exe`；
未放置时照常打包，运行时按 `PF_YTDLP` → 应用目录 → 开发态 vendor → PATH 顺序查找，找不到自动降级。
设置页「播放与缓存 → 站点提取（yt-dlp）」可开关该功能并查看版本。

### 3. 编译

```bash
# Rust 内核（产物：apps/core/target/release/pf-core.exe）
cargo build --release --manifest-path apps/core/Cargo.toml

# Vue 前端
pnpm build

# 类型检查
pnpm -r typecheck
```

编译 Rust 部分需要 MSVC 环境变量可用（`LIB` / `INCLUDE` / `PATH` 中的 VC bin 目录）；
在 Git Bash 中若 `cargo` 不可见，先把 `$HOME/.cargo/bin` 加入 `PATH`。

### 4. 开发与打包

```bash
pnpm dev       # 启动 Tauri 桌面开发环境
pnpm dev:web   # 在浏览器中预览 Vue 界面
pnpm dist      # 构建 NSIS 安装包和便携版
pnpm dist:dry  # 查看打包命令和产物路径
```

`pnpm dist` 使用 `pnpm core:build` 生成的 `pf-core.exe`、`pf-update-helper.exe` 和 libmpv DLL。日常打包沿用当前应用版本，在 `apps/desktop/release/local/` 生成 `PolyFrame.Player.Setup.exe`、`PolyFrame.Player.exe` 及对应 SHA256 文件。`--portable` 或 `--installer` 可只构建一种形态。便携版从同一套 Tauri 产物生成，可用 `PF_MAKENSIS` 指定 NSIS 编译器。

正式发布时设置版本号，再用 `pnpm dist --release` 生成 `apps/desktop/release/<version>/` 下的 `PolyFrame.Player.<version>.Setup.exe` 和 `PolyFrame.Player.<version>.exe`，并上传至同版本的 GitHub Release。应用从 GitHub 官方发布元数据读取资产的 SHA256 摘要。下载通道可在设置页调整。自动下载完成并校验通过后，左下角显示「点击重启生效」。

`pnpm smoke` 使用已编译的内核与本地 HTTP 测试源，验证 RPC、代理回源、多源容错、缓存和导出。

## 运行期配置

以下参数**不写入仓库**，通过界面或本机数据库保存：

| 配置 | 位置 | 说明 |
|---|---|---|
| TMDB API Key | 设置页 → 评分增强 | 未配置时评分为空，不影响播放 |
| 弹幕 AppId / AppSecret | 设置页 → 弹幕 | 仅存本机 `settings` 表，不进日志 |
| 网盘授权 | 网盘页 | token / cookie 整段 JSON 落本机库，按账号标记过期 |
| 缓存策略 | 设置页 | 默认「预缓存」 |

运行数据目录：`%LOCALAPPDATA%\PolyFrame\`（数据库 `core.db`、分片缓存、`logs\app-YYYY-MM-DD.log`）。

环境变量 `PF_TMDB_API` 可覆盖 TMDB 接口地址（默认 `https://api.themoviedb.org/3`）。

## 目录结构

```
apps/
  core/            Rust 工作区（crates/*、scripts/ 端到端与冒烟脚本）
  desktop/         Tauri 应用（src-tauri/ 桌面壳、src/renderer/ 渲染层）
  video-home/      首页原型 HTML
packages/shared/   RPC 协议与共享类型
docs/              各阶段设计 / 交付 / 排查记录
DESIGN.md          总体技术方案
```

## 文档

`docs/` 下按阶段归档实现记录，排查类问题（黑屏、起播失败、分页、任务分组）都有对应复盘。
`DESIGN.md` 和 `docs/` 保留各阶段的设计与实现记录。当前桌面架构和构建方式见本页。

## 许可

[MIT](LICENSE)。第三方组件遵循各自许可：mpv / libmpv 为 GPL/LGPL，Tauri、Vue、Arco Design Vue、hls.js 等见其仓库。
分发时若静态链接 libmpv，需一并满足 GPL 条款。
