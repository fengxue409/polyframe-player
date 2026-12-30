# P60 Android 端设计方案（Tauri 2 复用方案）

> 状态：设计已确认（2026-12-23），待进入 P0 实施
> 适用范围：Android 8.0+（API 26）、arm64-v8a、单 APK 分发

## 0. 确认结论

| 决策项 | 结论 |
|---|---|
| 技术路线 | Tauri 2 复用：Vue 3 渲染层 + Rust 内核交叉编译进 APK，内核以库形式进程内运行 |
| 播放内核 | Media3 ExoPlayer 为主（SurfaceView 置于 WebView 下层），hls.js 保留兜底 |
| 首版范围 | 分期：首版主链路（首页/搜索/收藏/详情/播放/历史/设置），二期离线，三期工具页与更新 |
| 目标系统与分发 | 最低 Android 8.0（API 26），arm64-v8a，GitHub Release APK + 应用内更新 |

默认约定（未另行提出即按此执行）：

- Android 数据独立，不与桌面端共享/同步数据库；预留设置导出，不做局域网同步。
- 不上架 Google Play；发布走 GitHub Release APK。
- 界面仅中文。
- Release 只打 `arm64-v8a`；本地调试如需模拟器，可按需追加 `x86_64`。
- 桌面端现有 UI 与行为不做改动，所有复用改造以「桌面回归全绿」为硬约束。

## 1. 目标与非目标

**目标**

1. 复用现有 Rust 内核（`pf-core/pf-engine/pf-proxy/pf-parser/pf-danmaku/pf-netdisk/pf-magnet`），Android 上的多源聚合、分片缓存、AES 解密、三档缓存策略、弹幕、网盘、磁力链路与桌面一致。
2. 复用 Vue 3 渲染层的 Pinia stores 与 `lib/` 业务逻辑，只重建移动端壳层、导航与视口布局。
3. 使用原生 Media3 ExoPlayer 播放，支持硬解、音轨/字幕、倍速、画中画、通知栏与后台播放。
4. 首版即可完成「浏览片库 → 搜索/收藏 → 详情选集 → 多源播放 → 历史续播 → 弹幕」完整主链路。

**非目标（本期不做）**

- 桌面端的小窗、独立弹幕窗、Windows 标题栏、NSIS 更新器、`pf-mpv` 内置 libmpv。
- 与桌面端实时数据同步、多设备登录、云同步。
- Google Play 上架与合规改造。
- 平板横屏专属布局、Android TV、折叠屏专项（按响应式自然适配为准）。

## 2. 技术选型

| 层 | 选型 | 说明 |
|---|---|---|
| 应用壳 | Tauri 2（Android target） | 与桌面共用 `@tauri-apps/api` 与 `invoke`/事件模型 |
| 界面 | Vue 3 + Pinia + TypeScript + 现有设计 token | 复用 `stores/`、`lib/`、`packages/shared`；移动端新增壳与视图 |
| Rust 内核 | 现有 crate 工作区，`pf-core` 增加 lib target | 在 Tauri 进程内以 tokio 线程启动，监听 127.0.0.1 随机端口 |
| 播放器 | Media3 ExoPlayer（Kotlin 扩展）+ hls.js 兜底 | SurfaceView 在 WebView 下层，Vue 控制层与弹幕在上层 |
| 系统集成 | Kotlin：前台服务、MediaSession、画中画、通知、安装器 | 通过 Tauri 移动端插件（自定义 command/event）暴露给 JS |
| 存储 | 应用私有目录 + MediaStore | `files/polyframe`（核心数据）、`cache`（分片）；导出写公共 Movies/Downloads |
| 分发 | GitHub Release APK | 校验 SHA256，应用内下载后调起系统安装（`REQUEST_INSTALL_PACKAGES` + FileProvider） |

## 3. 总体架构

```
┌──────────────── Android App（单进程）────────────────┐
│  Tauri 2 Android（Rust 壳 + Wry WebView）              │
│   ├─ WebView：Vue 3 渲染层                             │
│   │    ├─ MobileApp（底部导航 / 移动布局 / 手势）      │
│   │    ├─ 复用 stores + lib + packages/shared          │
│   │    └─ window.polyframe 桥（Android 实现）          │
│   ├─ Kotlin 扩展（Tauri 移动插件）                     │
│   │    ├─ Media3 ExoPlayer（SurfaceView 底层）         │
│   │    ├─ MediaSession / 通知栏 / 画中画 PiP           │
│   │    ├─ 前台服务（后台播放与下载保活）                │
│   │    └─ APK 安装、MediaStore 导出、系统返回键/方向    │
│   └─ Rust 壳：启动并连接进程内内核                     │
│        └─ tokio 线程：pf-core(lib)                     │
│             ├─ pf-engine / pf-proxy / pf-parser        │
│             ├─ pf-danmaku / pf-netdisk / pf-magnet     │
│             └─ SQLite + 分片缓存（应用私有目录）        │
└──────────────────────┬─────────────────────────────────┘
                       │ 127.0.0.1 本地代理（/m3u8、/file、网盘 shim）
                       ▼
       ExoPlayer（主）/ WebView <video> + hls.js（兜底）
```

**启动时序**

1. `tauri::Builder` 进入 `setup` 后，在后台 tokio runtime 启动 `pf_core::start(CoreConfig{ data_dir, cache_dir, … })`。
2. 内核完成建库、本地代理绑定、任务恢复后返回 `CoreHandle { rpc_port, proxy_port, rpc_token, … }`。
3. Rust 壳复用桌面 `Core` 客户端的 NDJSON 连接逻辑（`PF_AUTH` 握手 → `core.hello`），把状态与 `pf-event` 通知转发给 WebView。
4. 渲染层拿到 `core.hello` 的 `proxyPort/proxyToken` 后拼出代理播放地址，流程与桌面完全一致。

**为什么内核仍在 127.0.0.1 上走 TCP RPC**

- 不重写约 100 个 RPC 处理器与事件广播；
- 桌面二进制的 stdin/stdout 端口发现协议保持兼容，Android 只是跳过 stdout 改由 `CoreHandle` 直接返回端口/token；
- 本地回环在 Android 上可用（需 `android:usesCleartextTraffic` 或 network security config 放行 `127.0.0.1`）。

## 4. 工程改造

### 4.1 `apps/core`：内核库化与平台适配

| 改动 | 内容 |
|---|---|
| lib + bin 拆分 | `pf-core` 新增 `src/lib.rs`，导出 `CoreConfig` / `CoreHandle` / `start()`；`src/main.rs` 保持现有独立进程入口，仅做参数采集后调用 lib，并向 stdout 打印端口协议 |
| 数据目录参数化 | 去掉 `data_root()` 对 `LOCALAPPDATA` 的硬编码；`CoreConfig.data_root` 由宿主传入（桌面：`%LOCALAPPDATA%/PolyFrame` 或 `PF_DATA_DIR`；Android：`filesDir/polyframe`） |
| 平台裁剪 | `pf-mpv` 依赖改为 `[target.'cfg(windows)'.dependencies]`；`pf-core` 中 mpv RPC 在非 Windows 返回「不支持」；`pf-update-helper`、yt-dlp 兜底在 Android 不启用 |
| 路径与导出 | 所有缓存/磁力/弹幕/网盘路径都派生自 `data_root` 与 `cache_root`；`task.export` 输出到宿主给定的可写路径（Android 由 Kotlin 先生成 MediaStore 目标） |
| 系统代理 | reqwest 的 `system-proxy` 在 Android 上不读取桌面系统代理，必要时后续接入 Android ProxyInfo |
| 证书 | rustls native roots 在 Android 不可用时补充 webpki-roots / 系统 CA 读取，验证 HTTPS 源站 |

**依赖交叉编译审计（P0 实测项）**

| 依赖 | 风险 | 处置 |
|---|---|---|
| `rusqlite`（bundled） | 需 NDK clang 编译 SQLite C 源码 | 设置 `CC_aarch64-linux-android` / `AR` 指向 NDK 工具链，预期可用 |
| `librqbit` | 依赖树较大，含 TLS | 先 `cargo check --target aarch64-linux-android` 验证，必要时调整 feature 为 rustls |
| `reqwest` + `rustls` | 根证书来源、ring 在 Android 的构建 | 保留 `rustls-tls`，关闭不可用 feature，补充根证书来源 |
| `pinyin` / `aes` / `cbc` / `sha2` / `hyper` | 纯 Rust | 预期无改动 |
| `pf-mpv` | Windows 专用 | target 裁剪，Android 不编译 |

### 4.2 `apps/desktop` Tauri 工程：增加 Android 目标

- 新增 `src-tauri/src/lib.rs`，承载 `run()` 与 `#[cfg_attr(mobile, tauri::mobile_entry_point)]`；`main.rs` 仅保留桌面入口（调用 lib 的 `run_desktop()`），保证桌面行为不变。
- `tauri android init` 生成 `src-tauri/gen/android`；`tauri.android.conf.json` 单独覆盖移动端窗口/包名 `com.polyframe.player`、minSdk 26、targetSdk 35。
- 桌面专属模块（`windows.rs`、`update.rs`、`portable_shortcut.rs`）保持 `#[cfg(windows)]`；移动端在 `mobile.rs` 提供同名 action 的兼容实现，`window.polyframe` 的方法签名保持不变。
- Android 权限：`INTERNET`、`ACCESS_NETWORK_STATE`、`FOREGROUND_SERVICE`、`FOREGROUND_SERVICE_MEDIA_PLAYBACK`、`FOREGROUND_SERVICE_DATA_SYNC`、`POST_NOTIFICATIONS`、`REQUEST_INSTALL_PACKAGES`；不申请广泛存储权限。
- WebView 配置：允许 `127.0.0.1` 明文（network security config 仅限 localhost 域）；播放页需要透明背景（由 Kotlin 设置 WebView 背景色与页面 CSS 配合）。
- 包体：单个 Tauri Android 工程同时保留 Windows 构建，用构建参数/平台 cfg 区分，不影响 Windows 的 `pnpm dev` 与 `pnpm dist`。

### 4.3 Android 原生扩展（Kotlin）

以 Tauri 移动端插件形式实现，JS 通过 `invoke('plugin:polyframe|…')` 调用、`listen` 接收事件：

| 能力 | 接口（示意） | 说明 |
|---|---|---|
| 播放器表面 | `player.attach(stageRect)` / `player.detach()` / `player.setRect` | 在 Activity 根布局底层添加 Media3 `PlayerView`，按 WebView 中舞台元素的 `DOMRect`（CSS px × dpr）同步位置与圆角裁切 |
| 播放控制 | `player.load(url, opts)` / `play` / `pause` / `seek` / `setSpeed` / `setVolume` / `selectTrack` / `stop` | 对应桌面 `mpv.*` 控制面；状态经 `player.state` 事件推送 |
| 后台与系统 | `service.start(type)` / `pip.enter()` / `audioFocus` / `orientation.lock()` | 前台服务类型：`mediaPlayback`（播放）/`dataSync`（后台下载）；PiP 由 Activity 调 `enterPictureInPictureMode` |
| 导出与安装 | `storage.export(taskId)` / `installer.install(apkPath)` | MediaStore 写入 Movies/PolyFrame；FileProvider + `ACTION_VIEW` |
| 系统事件 | `onBack` / `onPause` / `onResume` / `onConfigurationChanged` | 分发给渲染层做返回双层退出、暂停和横竖屏适配 |

### 4.4 渲染层：移动端壳与平台桥

- 构建期平台开关：`vite.config.ts` 通过 `define: { __PLATFORM__: '"android"' | '"desktop"' }`（或 `.env.android`）区分入口；桌面产物与 `index.html`/`mini.html`/`overlay.html` 保持原样。
- Android 入口挂载 `mobile/MobileApp.vue`；新增 `src/renderer/src/mobile/`：`MobileApp.vue`、`MobileNav.vue`、`mobile.css`、移动端视图（如 `MobileHomeView.vue`、`MobilePlayerView.vue`、`MobileSettingsView.vue`）。
- 复用原则：优先复用 store 与业务函数；当桌面组件以桌面布局为主时，移动端只新建模板与样式，不复制业务逻辑。共用组件通过 `isMobile`/CSS 变量微调（如 `CatalogDetailModal` 在手机上改为全屏页或底部抽屉）。
- `lib/desktop.ts` 增加 Android 分支：实现与桌面同形的 `window.polyframe`（`rpc/status/onEvent/onStatus/diag/...`），桌面专属方法在移动端为 no-op 或映射到 Kotlin 扩展；stores 无需感知平台。
- 路由：现有 `player.route` 保留；移动端追加 `mobileTab` 概念与页面栈（首页 → 详情 → 播放；播放页返回保留首页滚动位置）。

## 5. 播放器设计（Media3 ExoPlayer）

### 5.1 引擎抽象

- `stores/player.ts` 的 `engine` 从 `'hls' | 'mpv'` 扩展为 `'hls' | 'mpv' | 'exo'`；Android 默认 `exo`，`hls` 作为兜底（解码失败或用户手动切换）。
- `exo` 的控制接口沿用现有 mpv 封装思路（`exoLoad/exoPlay/exoPause/exoSeek/...`），状态统一为 `NativePlayerState`：

```ts
interface NativePlayerState {
  playing: boolean
  paused: boolean
  buffering: boolean
  timePos: number
  duration: number
  bufferedPos: number
  eof: boolean
  loadId: number
  seekId: number
  speed: number
  tracks: { id: string; kind: 'audio' | 'video' | 'text'; label: string; selected: boolean }[]
  error?: string
}
```

- 通知事件 `player.state`（Tauri event 或内核通知均可；优先由 Kotlin → Rust 壳 → `pf-event` 同通道转发，减少两套订阅）。

### 5.2 地址与格式

| 来源 | 播放地址 | ExoPlayer 处理 |
|---|---|---|
| 采集站 HLS | `http://127.0.0.1:{proxy}/m3u8/{token}/{task}/playlist.m3u8` | HLS 模块；AES 已在代理解密，`METHOD=NONE` |
| MP4 直链/多镜像 | `http://127.0.0.1:{proxy}/file/{token}/{task}` | Progressive；代理按 Range 组装 |
| 网盘 | 代理 shim `/v.mp4/...` | Progressive |
| 磁力 | 代理解析后的本地/流式地址 | Progressive / 本地文件 |
| 外挂直链 | 直连 URL | Progressive（不需要代理时） |
| 导出/离线文件 | 本地文件 URI | `file://`（通过代理或 ContentProvider 授权） |

- 字幕/音轨：ExoPlayer `TrackSelector` 对齐现有 `mpv.tracklist` 行为（自动选默认 + 用户切换）；内嵌字幕优先，外挂 ASS 字幕走现有 `DanmakuLayer`/渲染层，不依赖 ExoPlayer 字体渲染。
- 编码：H.264/HEVC/VP9/AV1 取决于设备硬解，ExoPlayer 自动选择；不支持的编码回退 `hls` 引擎并给出换源提示。MKV 等容器依赖 Media3 Extractor 能力，按真机验证结果决定是否需要额外扩展。

### 5.3 Surface 叠层

- Android 端 `PlayerView` 使用 `SurfaceView` 默认模式，加入 Activity 内容视图最底层（WebView 在其上），与桌面 libmpv 子窗口思路一致。
- 渲染层用 `ResizeObserver` + `getBoundingClientRect()` 上报舞台矩形；Kotlin 设置 `PlayerView` 的 `LayoutParams`；全屏/横屏/画中画切换时重新上报。
- WebView 页面需透明背景；播放舞台区域不得有实色背景遮挡；控制条与 `DanmakuLayer` 保持 WebView 内渲染。
- 弹幕时钟：`DanmakuLayer` 当前读取 `<video>` 的 `currentTime`/事件；`exo` 引擎下改由播放器状态时钟驱动（与桌面 mpv 的 `DanmakuOverlay` 协议一致），保持轨道与设置逻辑不变。

### 5.4 系统集成

- **画中画**：Android 8.0+ `enterPictureInPictureMode`；`PlayerView` 自动进入 PiP 布局；替代桌面小窗，不移植 mini 窗口。
- **通知栏与后台**：Media3 `MediaSessionService` + `DefaultMediaNotificationProvider`，提供播放/暂停/上一集/下一集/进度；`ForegroundService` 保活；音频焦点由 `AudioFocusManager`/Media3 处理，来电/其他应用播放时自动暂停。
- **手势与全屏**：单击显示/隐藏控制条，双击播放/暂停，左右滑进度（带时间气泡），上下滑音量/亮度，长按 2x 倍速；横屏沉浸式（隐藏状态栏/导航栏），支持旋转锁定；返回键先收起控制层/弹层，再退出播放。
- **多源/切源**：保留现有 `latestTask/sources` 与任务重建逻辑；换源即 `load` 新地址并保持进度（按当前 `timePos` seek）。

## 6. 移动端界面与交互

**导航（首版）**

- 底部 Tab：`首页`、`历史`、`任务`（二期接入）、`我的`（设置入口）；Android 无侧边栏。
- 首页：搜索框置顶；今日热门轮播全宽展示；片库/收藏分段；海报网格 2 列（横屏/平板 3–4 列）；筛选与分类改为底部抽屉；滚动到底加载更多；回到顶部浮动按钮保留。
- 详情：桌面弹层在移动端改为全屏详情页（返回手势/按钮回到首页），保留选集、片源选择、收藏、评分信息。
- 播放页：竖屏时上方 16:9/等比舞台 + 下方信息与选集；横屏/进入全屏时舞台铺满 + 覆盖控制条；信息侧栏改为播放页内可展开面板（二期可精简）。弹幕开关、弹幕设置入口移入控制条面板。
- 历史：卡片列表（海报 + 进度条 + 继续观看），左滑删除。
- 设置：单列卡片；保留分区锚点，改为顶部下拉或折叠分组；保留缓存策略、播放来源、TMDB、弹幕凭据、诊断日志导出。
- 安全区与系统栏：`env(safe-area-inset-*)` 适配刘海/手势条；状态栏亮色主题切换；触摸目标 ≥ 44px；禁用 hover 依赖。

**点击区间（首版落地页面）**

| 页面 | 首版 | 二期 | 三期 |
|---|---|---|---|
| 首页（片库/搜索/收藏/详情/轮播） | ✅ | | |
| 播放（ExoPlayer/多源/清晰度/选集/倍速/历史/弹幕） | ✅ | | |
| 历史 | ✅ | | |
| 设置（缓存策略/TMDB/弹幕/关于） | ✅ | | |
| 任务/预缓存/媒体库/导出 | | ✅ | |
| 解析 / 网盘 / 磁力 | | | ✅ |
| 应用内 APK 更新 | | | ✅ |

## 7. 分期实施与验收

### P0 环境与骨架

- 安装 Android NDK 27、Temurin JDK 21（AGP/Gradle 兼容）、`rustup target add aarch64-linux-android`；`ANDROID_HOME/NDK_HOME/JAVA_HOME` 写进本地构建说明（不入库）。
- `pf-core` lib 化 + 数据目录参数化；`cargo check/build --target aarch64-linux-android` 通过；桌面 `cargo build --release`、`pnpm smoke` 回归通过。
- Tauri Android `init` + 生成工程；空壳 APK 在模拟器/真机启动，WebView 显示 `core online` 状态；进程内内核 RPC + 本地代理可访问。
- 验收：APK 安装启动 → `core.hello` 成功 → 浏览器/WebView 打开 `/m3u8/...` 可拿到代理响应。

### P1 主链路（首版交付）

- 渲染层 Android 入口、移动壳与底部导航、`window.polyframe` Android 桥、首页/搜索/收藏/详情/历史/设置适配。
- Media3 ExoPlayer 引擎接入（attach/rect、load/play/pause/seek/speed/volume、状态事件、轨道切换）、弹幕时钟适配、hls.js 兜底、PiP/MediaSession/前后台基础。
- 验收：真机从首页搜索出片 → 详情选集 → 多源播放 → 清晰度/倍速/选集切换 → 弹幕显示 → 退出回历史续播；桌面 `pnpm typecheck`/`pnpm build`/`pnpm smoke` 全绿。

### P2 离线能力

- 任务页、三档缓存模式、预缓存、媒体库/收藏管理、合并导出到 MediaStore、前台服务后台下载、通知进度。
- 验收：后台切走继续下载；断点续传；导出文件出现在系统「电影」；缓存清理策略生效。

### P3 工具页与更新

- 解析页（应用内 WebView 嗅探替代桌面隐藏窗口）、网盘 OAuth/账号与播放、磁力任务与选片、APK 应用内更新（检查/下载/校验/安装）。
- 验收：解析直链可播；网盘账号登录与列表可播；磁力添加→选片→起播；应用内下载新 APK 并调起安装。

## 8. 风险与对策

| 风险 | 影响 | 对策 |
|---|---|---|
| Rust 依赖 NDK 交叉编译失败（rusqlite/librqbit/ring） | P0 阻塞 | 逐 crate `cargo check --target` 定位；必要时替换/裁剪 feature；保留桌面构建不变 |
| WebView 与 SurfaceView 层级/尺寸不同步 | 播放黑屏/错位 | 固定 Activity 根布局层级；ResizeObserver + 配置变化重报；真机多机型验证；hls.js 兜底可用 |
| Tauri 移动端无法使用桌面多窗口 API | 小窗/弹幕窗/嗅探窗失效 | 移动端不做多窗口；PiP 替代小窗；insets/全屏由单窗口状态驱动；嗅探改为应用内 WebView |
| WebView 混合内容/明文限制 | 代理地址加载失败 | network security config 仅放行 127.0.0.1；Tauri 前端使用 http scheme 或启用 mixed content |
| 本地代理端口/回环在部分 ROM 受限 | 内核连接失败 | 仅绑定 127.0.0.1 随机端口；启动自检并上报状态；日志持久化到应用私有目录 |
| 后台被厂商省电策略杀进程 | 下载/播放中断 | 前台服务 + 通知常驻；任务状态落库，重启恢复；引导用户关闭电池优化 |
| Android WebView 性能与解码能力差异 | 弹幕/UI 掉帧、部分编码不可播 | 主链路走 ExoPlayer 硬解；hls.js 仅兜底；长列表虚拟化与图片懒加载 |
| 桌面端回归被破坏 | 桌面不可用 | 所有共享改动由 `pnpm -r typecheck`、`pnpm build`、`cargo test`、`pnpm smoke` 把关；平台专属代码用 cfg/条件分支隔离 |
| 上架/版权合规 | 分发受限 | 不上架 Play，按现状 GitHub Release + 现有免责声明 |

## 9. 环境与命令备忘（P0 实测记录）

### 9.1 已安装工具链（2026-12-23）

| 组件 | 位置 / 版本 |
|---|---|
| Android SDK | `D:\MyWorks\2024\Android\SDK`（platforms/android-35、build-tools/35.0.0、platform-tools、emulator、AVD Pixel_Fold_API_35/x86_64） |
| Android NDK | `D:\MyWorks\2024\Android\SDK\ndk\27.2.12479018`（r27c，从 dl.google.com 下载后解压并改名） |
| JDK | `D:\tfDatas\Tools\jdk-21\jdk-21.0.13.1+2`（Temurin 21.0.13.1，替代系统默认 JDK 25 供 Gradle 使用） |
| Gradle | 9.6.1（Tauri 生成工程指定；手动从腾讯镜像下载并解压进 `~/.gradle/wrapper/dists/gradle-9.6.1-bin/<hash>/`，写 `gradle-9.6.1-bin.zip.ok`） |
| Rust 目标 | `aarch64-linux-android`、`x86_64-linux-android`（rustup 已安装） |
| Tauri / AGP / Kotlin | Tauri CLI 2.12.6 / AGP 9.3.1 / Kotlin 2.2.10（`tauri android init` 生成） |

构建时必须设置环境变量（仅本机，不入库）：

```bash
export JAVA_HOME="D:/tfDatas/Tools/jdk-21/jdk-21.0.13.1+2"
export ANDROID_HOME="D:/MyWorks/2024/Android/SDK"
export NDK_HOME="D:/MyWorks/2024/Android/SDK/ndk/27.2.12479018"
export PATH="$HOME/.cargo/bin:$PATH"
```

**推荐入口（P64 起）**：`apps/desktop/scripts/android.mjs` 会自动定位 NDK（`NDK_HOME` / `ANDROID_NDK_HOME` / `ANDROID_HOME/ndk/<最新>` / 系统默认 SDK 路径），为 `aarch64-linux-android` 注入 `CC/CXX/AR/RANLIB/linker`（优先 API 26 clang wrapper，与 minSdk 26 对齐），补齐 `~/.cargo/bin` 到 `PATH`，并在编译前清理 `tauri-plugin-*` 残留的 `android/.tauri`（避免重复构建报 `os error 183`）。因此直接跑 `pnpm android:check` / `pnpm android:build` 不再需要手动导出 NDK 工具链变量（`ANDROID_HOME` 或 `NDK_HOME` 至少能定位到 NDK 即可）。

### 9.2 P0 实测结果

- **内核库化**：`pf-core` 已拆为 `lib.rs`（`CoreConfig` / `CoreHandle` / `start()` / `default_data_root()`）+ 桌面薄 `main.rs`；数据目录支持 `PF_DATA_DIR` 覆盖；`pf-mpv` 改为 `[target.'cfg(windows)'.dependencies]`，非 Windows 的 `mpv.*` RPC 返回 -32001。
- **依赖适配**：`librqbit` feature 由 `default-tls` 改为 `rust-tls`（避免 Android 上 `openssl-sys` 无法交叉编译；同时解决其 `librqbit-sha1-wrapper` 的 OpenSSL 依赖）。`cargo check --target aarch64-linux-android -p pf-core` 通过。
- **Tauri 壳**：`src-tauri` 已增加 `[lib] polyframe_player_lib`；`lib.rs` 承载 `run()` + `#[cfg_attr(mobile, tauri::mobile_entry_point)]`；桌面模块 `windows/update/portable_shortcut` 用 `#[cfg(windows)]` 隔离；非 Windows 实现 `desktop` 命令子集与 `Core::run_embedded`（进程内启动内核 + 连接本地 RPC + 事件桥接）；`main.rs` 缩为调用 `run()`。
- **Android 工程**：`tauri android init --ci --skip-targets-install` 生成 `src-tauri/gen/android`（已被 .gitignore 忽略；P1 引入 Kotlin 插件源码时改为跟踪源码目录）。生成模板的 `compileSdk/targetSdk = 37`、`minSdk = 24` 已按本方案改为 `compileSdk = 36`、`targetSdk = 35`、`minSdk = 26`（AGP 9.3.1 要求 `compileSdk >= 36` 与 `build-tools 36.0.0`，已补充安装 `platforms/android-36`、`build-tools/36.0.0`）。
- **Android 窗口创建**：主 `tauri.conf.json` 因桌面端手动 `WebviewWindowBuilder` 而设 `windows[0].create = false`，Android 端会导致不创建 WebView（白屏）。已新增平台配置 `src-tauri/tauri.android.conf.json`，覆盖为 `create: true`、`visible: true`。
- **移动端 `desktop` 命令子集**：`status/rpc/diag/diag-path/open-url` 正常工作；`update-state/config/check` 返回合法只读 `UpdateState` 桩（侧栏 `UpdateFooter` 直接读取 `currentVersion/phase`，返回 null 会触发 Vue 渲染异常导致整页空白）；其余桌面专属 action 返回安全空实现或错误。
- **P0 验证（模拟器 Pixel_Fold_API_35，x86_64 debug APK）**：
  - APK 安装启动成功，进程常驻，`libpolyframe_player_lib.so` 加载；`tauri.android.conf.json` 生效后 WebView 正常创建。
  - 应用日志：`[desktop] 启动 v0.2.10（Android 进程内内核）` → `[core-status] starting` → `[core-status] online`；logcat 中内核输出 `[pf-core] rpc=127.0.0.1:<port> proxy=127.0.0.1:<port> data=/data/user/0/com.polyframe.player version=0.1.0`，`core.db` 正常创建。
  - WebView 调试确认 DOM 已渲染出桌面版首页（TitleBar、媒体/工具导航、搜索、片库卡片等），`[ui-warn] libmpv 探测失败：libmpv 仅在 Windows 桌面端可用` 为预期的移动端降级提示。
  - 模拟器哔哩：Pixel_Fold_API_35 在无头 + swiftshader 下约 1 分钟后会 SIGSEGV，且 screencap 画面与 WebView DOM 不一致；P1 建议改用手机 AVD 或真机验证 UI。
- **构建期注意事项**：
  - Gradle wrapper 直连 `services.gradle.org` 10s 超时，需预置 Gradle 分发（腾讯镜像 `mirrors.cloud.tencent.com/gradle/` 可用）。
  - `tauri-plugin-*` 的 Android 构建脚本会把 `tauri-api` 复制到 registry 源码目录的 `android/.tauri/tauri-api`；**重复执行 Android 构建时若已存在该目录会报 os error 183**，需删除 `tauri-plugin-*` 的 `android/.tauri` 并 touch 对应 `build.rs` 后再构建（P1 需固化到本地构建脚本或升级插件规避）。
  - 前端仍复用现有 `apps/desktop/src/renderer` 构建产物（P0 不改界面）；APK 仅用于 P0 链路验证，P1 再切换移动端入口与布局。
- **数据目录**：当前 `data_root()` 在 Android 走 `app_local_data_dir()`（实测 `/data/user/0/com.polyframe.player`，`core.db/logs/cache` 均在其下），磁力目录由 `cache` 父目录推导为 `root/magnet`；P1 再评估是否将 cache 独立到 `cacheDir`。
- **调试**：`gen/android/.../MainActivity.kt` 在 `BuildConfig.DEBUG` 下开启 `WebView.setWebContentsDebuggingEnabled(true)`，便于用 `adb forward` + CDP 排查（gen/ 目录被忽略，P1 迁入可跟踪的 Kotlin 源码位置）。

### 9.3 常用命令

```bash
# 内核桌面检查 / 单元测试 / 冒烟（在 apps/core）
cargo check -p pf-core
cargo test --workspace
pnpm smoke

# Android 目标检查（自动注入 NDK clang/linker 与清理插件残留，根目录执行）
pnpm android:check

# 构建 debug APK（自动注入 NDK 环境；首次会先 build 前端）
pnpm android:build
```

## 10. 后续待记录

- P0 收尾：APK 安装启动与 `core.hello` 验证结果、真机/模拟器首启日志。
- 每个阶段完成后的交付补充写入「验收」对应小节，并保持本文件为 Android 端稳定设计基线。
