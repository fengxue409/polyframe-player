# P62 PC 端 P2P 视频加速改造升级设计方案

> 状态：已实施并完成本地端到端联调（P62-A 内核与协议 + P62-B 桌面端界面与可观测性；真机 Android 回归/实体双机防火墙放行待人工确认）
> 关联：P61 局域网 P2P 加速与手机互联（P61-A / B / C 已实施并通过验证）；P60 Android 端
> 目标：在 P61 协议与 `pf-lan` 运行时之上，把 PC 从「只做 Hub 供片」升级为「Hub + Peer 客户端」双角色——PC 播放时也能从局域网内已配对的对端（另一台电脑，后续手机）取已缓存分片加速；供片能力保留且补齐统计。

---

## 0. 结论摘要

| 决策项 | 方案 |
|---|---|
| 拓扑 | **PC 双角色**：可同时作为 Hub（给手机/其他电脑供片）与 Peer 客户端（从其他电脑取片）。P61 的「电脑 Hub / 手机 Client」角色保留不变 |
| 协议 | **不改 wire 协议**：复用 P61 全部 `/lan/v1/*` 接口（`info`、`pair/*`、`ping`、`history/*`、`peer/session|playhead|seg|status`、`DELETE`），`proto` 仍为 1；新增的只是 RPC/状态字段（向后兼容） |
| 能力判定 | 不再以单值 `role` 决定「能否取片」，改为按凭据派生：**`canPull`** = 本机持有对端 token（`data_root/lan/peers/<id>.json`）；**`canServe`** = 对端持有本机 token（`lan_peers.token_hash` 非空） |
| 配对 | 复用「电脑显示 6 位配对码 → 另一方发现/手动填地址 → 输入配对码 → 主机端确认」；PC-B 作为客户端配对 PC-A 即可获得 A 的缓存加速。双向加速需两方向各配一次（v1 不做一键双向） |
| 取片链路 | 引擎注入点已在 PC 端生效（`service.rs` 两端都注入 `PeerClient`）；只需把 `choose_peer` 从 `role=="host"` 改为 `canPull` + 全局开关，并优先在线对端。600ms（代理热路径）/3000ms（后台预取）超时与「3 次失败熔断 15s」保持不变 |
| 供片链路 | Hub 的 `peer/session`、`/seg`、`/playhead` 逻辑不变；新增服务端供片计数（`serveHits` / `serveBytes`、每会话 `servedHits` / `servedBytes`），修正 PC 设置页「加速统计」误用客户端计数的问题 |
| 界面 | PC 端「设置 → 设备与互联」拆为四块：**本机互联（服务端）**、**加速来源（客户端）**、**加速与同步（服务端）**、**已关联设备**；手机端界面不改 |
| 可观测性 | `lan.status` 增量字段（`peers[].canPull/canServe`、`cache.serve`、会话 `servedHits/servedBytes`）；播放页调试抽屉增加「局域网加速」行（当前任务 `peerHits/peerBytes`） |
| 安全 | 沿用 TLS 自签证书固定 + Bearer token + 逐设备权限；只按 URL 精确匹配、绝不跨源拼接；默认不监听 |
| 回归门禁 | `pnpm smoke:lan` 18 项、`pnpm smoke` 46 项、`cargo test -p pf-engine -p pf-lan -p pf-core`、`pnpm typecheck`、`pnpm build` 全绿；Android 端零改动 |

**开源参考**：LocalSend / KDE Connect（自签证书固定 + 配对码 + 接收确认）、Syncthing（设备名册合并与最近地址优先）、Peer-assisted HLS / P2P-CDN（分片级 Peer 缓存 + 回退 + 熔断）。

---

## 1. 背景、现状与目标

### 1.1 现状（对照代码）

| 环节 | 现状 | 位置 |
|---|---|---|
| 名册角色 | 主机端批准配对后，把对端记为 `role="client"`（只存 `token_hash`） | `apps/core/crates/pf-lan/src/hub.rs` L130-187（`approve_pair`） |
| 客户端名册 | 发起配对的一方轮询成功后在名册写 `role="host"`，并把 token + 对端证书存独立文件 `data_root/lan/peers/<peerId>.json` | `apps/core/crates/pf-lan/src/client.rs` L402-414；`identity.rs` L167-195 |
| 取片选源 | `host_peers()` 只挑 `role=="host"`；PC 侧记录的手机全是 `role="client"`，因此 **PC 播放永远不会走对端取片** | `client.rs` L22-37（`host_peers` / `choose_peer`） |
| 引擎注入 | `LanService::start` 在两端都注入 `PeerClient`；`proxy_fetch_segment`（当前播放，等 600ms）与 `fetch_on_sources`（后台预取，等 3000ms）已优先 `peer_fetch_segment`；`note_playhead` 已向对端发 hint | `service.rs` L280-282；`pf-engine/src/lib.rs` L2169-2197、L3912-3916、L4001-4004、L4181 |
| 熔断与回退 | 连续 3 次传输失败熔断 15s；425/404 视为正常未命中不计失败；410 会话过期重建一次 | `client.rs` L461-488、L589-618 |
| PC 设置页 | `__PLATFORM__ !== 'android'` 只渲染 Hub 管理视图；发现/配对/客户端开关只在 Android 分支渲染 | `apps/desktop/src/renderer/src/components/SettingsView.vue` L21、L1496-1672（PC）、L1675-1802（Android） |
| 加速统计 | `PeerStats{hits,misses,bytes}` 只统计客户端取片命中；Hub 的 `/seg` 返回成功时未计数。PC 设置页「命中 N 次 · 已节省 X」读的就是客户端计数，**PC 上恒为 0** | `pf-engine/src/lib.rs` L307-314、L2157-2166；`hub.rs` L697-757；`SettingsView.vue` L1614-1625 |
| 发现 | UDP 广播探测不排除本机 `deviceId`，PC 同时做 Hub 与客户端时会在扫描结果里看到自己 | `pf-lan/src/discovery.rs` L31-70；`service.rs` L480-494 |
| 名册写入 | `lan_upsert_peer` 冲突时整行覆盖 `role`、`cert_fp/cert_hex`、`permissions`、`addresses`；双向配对时后写的一方可能把先前的证书清空、权限重置 | `pf-engine/src/lan_store.rs` L661-703 |
| 客户端权限语义 | `choose_peer` 还检查 `peer.permissions.use_cache`、同步循环检查 `peer.permissions.sync_history`；而同一 `permissions` 字段在主机侧表示「本机授予对端的权限」——双向配对时一行记录会承载两套方向相反的语义，冲突 | `client.rs` L35-37、L118、L172；`hub.rs` L247-263 |

**结论**：PC 作为客户端参与加密取片，引擎、超时、熔断、协议、TLS 都已经具备；缺口集中在「角色/能力判定 + PC 端配对入口与界面 + 统计口径 + 名册合并语义 + 自发现过滤」。

### 1.2 目标

1. PC-B 播放与 PC-A 同 URL 的任务时，优先从 PC-A 已缓存/正在预缓存的分片取数据，缩短起播与拖动等待；未命中、PC-A 离线、超时自动回退源站，播放不中断。
2. PC 可作为 Hub 继续给手机 / 其他电脑供片，与「作为客户端」同时生效、互不干扰。
3. PC 设置页可发现并配对「加速来源电脑」，开关「使用对端缓存加速 / 自动同步观看记录」，查看两端统计（本机被对端加速命中 / 本机向对端提供分片）与当前会话。
4. 播放页调试抽屉展示当前任务的局域网加速命中与节省流量。
5. P61 既有手机↔电脑链路、18 项局域网冒烟、46 项内核回归、桌面构建与类型检查零回归；Android 端不改动。

### 1.3 非目标（本期不做）

- 不改 P61 的 HTTP 路径、字段与状态码；不新增端口、不引入新发现机制（mDNS/二维码仍留后续）。
- 不让手机作为 Hub 反向供片（协议已对称；列为 P62-C 预留，Android 端不在本期改动）。
- 不做多对端并行取片（跨 Peer 带宽聚合）——v1 单对端（在线且最近使用），结构上预留迭代。
- 不做公网、NAT 穿透、账号体系。
- 不追求跨重启持久化统计（与现有 `PeerStats` 一致，仅本次运行累计）。

---

## 2. 总体架构

```
┌──────────────── PC-A（Hub / 供片方，角色不变） ────────────────┐
│ 设置「设备与互联」：本机互联 + 配对码 + 加速与同步 + 供片统计     │
│  ┌ pf-lan Hub（TCP 47890 TLS · UDP 47891 发现应答） ─────────┐  │
│  │ 配对/名册/历史同步/Peer 会话 · 供片统计（新增）            │  │
│  └──────────┬───────────────────────────────▲───────────────┘  │
│             │ read_segment / note_playhead  │ /peer/session    │
│  ┌──────────┴──────── pf-engine TaskManager ─────────────┐     │
│  │ 缓存查询 · 调度 · proxy /seg /file                     │     │
│  └────────────────────────────────────────────────────────┘     │
└────────────────────────────────▲───────────────────────────────┘
                                 │ TLS（证书固定）Bearer token
                                 │ 发现/配对/同步/取片（协议不变）
┌──────────────── PC-B（Hub 可选 + Client 新增） ─────────────────┐
│ 设置「设备与互联」：加速来源（客户端）+ 本机互联（可选）+ 统计    │
│  ┌ pf-lan Client（后台循环 + PeerClient） ──────────────────┐  │
│  │ 发现/配对 · 心跳/历史推拉 · fetch_segment / hint_playhead │  │
│  └──────────┬───────────────────────────────────────────────┘  │
│             │ PeerSegmentSource（已注入）                       │
│  ┌──────────┴──────── pf-engine TaskManager ─────────────┐     │
│  │ 缓存命中直回；未命中 → 对端优先（600ms/3000ms）→ 源站    │     │
│  │ 任务/预取落盘到本机缓存（与 P61 手机端一致）              │     │
│  └────────────────────────────────────────────────────────┘     │
└─────────────────────────────────────────────────────────────────┘
```

**播放链路不变**：PC 的 libmpv / hls.js 仍只访问本机 `127.0.0.1` 代理；代理未命中时由 `proxy_fetch_segment` 先问对端，再回源站。弹幕、多源、预缓存、断点续存、导出均无需感知。

---

## 3. 角色模型与配对

### 3.1 双角色与能力判定

`lan_peers.role` 继续保留其历史含义（名册来源：`host` = 对端是主机、我配对了它；`client` = 对端是我批准的客户端），用于兼容既有 UI 与展示。但**能否取片/供片以凭据为准**：

| 能力 | 判定 | 说明 |
|---|---|---|
| `canPull`（对端可加速我） | `load_peer_secret(data_root, peer.id)` 存在且非空 | 本机持有对端 token 与固定证书，可调用对端的 `/ping`、`/history/*`、`/peer/*` |
| `canServe`（我可加速对端） | `store.lan_peer_token_hash(peer.id)` 非空 | 对端持有本机签发的 token；本机 Hub 据此鉴权 |

场景对照：

| 场景 | 记录方 | role | secret（本机持有对端 token） | token_hash（对端持有本机 token） | canPull | canServe |
|---|---|---|---|---|---|---|
| P61 现状：PC 被手机配对 | PC | `client`（手机） | 无 | 有 | false | true |
| P61 现状：手机被 PC 负责配对 | 手机 | `host`（电脑） | 有 | 无 | true | false |
| 本次：PC-B 配对 PC-A | PC-B | `host`（A） | 有 | 无 | **true** | false |
| 本次：PC-B 配对 PC-A | PC-A | `client`（B） | 无 | 有 | false | **true** |
| 双向：两方向各配一次 | 两端 | 覆盖为 `host`（不参与判定） | 有 | 有 | **true** | **true** |

**为什么不用 `role` 判定**：同一对设备既可能「我用它的缓存」也可能「它用我的缓存」，单值 `role` 无法表达且会在双向配对时被覆盖；而 token 文件与 `token_hash` 天然表示授权方向，且正是服务端鉴权的依据。

### 3.2 PC 作为客户端的配对流程（复用 P61 §3.3）

1. **PC-A**：设置 → 设备与互联 → 开启局域网互联 → 显示 6 位配对码（`lan.pair.start`，120s、最多 5 次尝试）。已有能力，不改。
2. **PC-B**：设置 → 加速来源 → 「扫描局域网」（`lan.discover`）或手动填 `IP:端口` → 输入 6 位配对码 → `lan.pair.connect {host, port, code, certHex}`。`certHex` 来自发现结果，用于首次固定证书；手动地址且无 `certHex` 时沿用现状（首连不固定、配对完成后保存证书）。
3. **PC-A**：收到 `lan.pair.incoming` → 界面卡片确认（可勾选「允许同步观看记录 / 允许使用本机缓存加速」）→ `lan.pair.approve`。
4. **PC-B**：后台轮询 `pair/status` → 保存 `lan/peers/<PC-A>.json`（token + certHex）+ `lan_peers` 行（role=`host`，地址、证书指纹）→ 唤醒客户端循环开始心跳 / 历史同步。
5. **PC-B 播放**：`choose_peer` 选中 PC-A → 会话引用同一任务 URL → 命中即用，未命中回退。

**文案调整**：PC 端确认卡片由「手机请求关联」改为「设备请求关联」；`pair.request` 的 `device` 字段已带 `platform`，PC 对端显示为 `windows`。PC-B 端将手机端的「已关联电脑 / 关联电脑」复用为「加速来源电脑 / 关联来源电脑」，可同时作为数据同步对端。

### 3.3 名册合并语义（双向配对安全）

`client.rs` 的 `poll_pair` 不再调用通用 `lan_upsert_peer` 整行覆盖，改调新增的 `lan_upsert_pull_peer`：

- 插入：写 `role="host"`、`cert_fp/cert_hex`、`addresses`、默认 `permissions`。
- 已存在（例如本机先前作为主机批准过同一设备）：只更新 `name/platform/role`、补齐非空 `cert_fp/cert_hex`、合并地址（新地址置前、去重）；**保留既有 `token_hash` 与 `permissions`**，不把主机侧已配置的授权清掉。

`hub.rs` 的 `approve_pair` 仍用 `lan_upsert_peer`，但冲突时：

- `cert_fp/cert_hex`：新值为空则保留旧值（`COALESCE(NULLIF(excluded.cert_hex,''), lan_peers.cert_hex)`）。
- `addresses`：合并去重（保留已有 + 追加新地址），不直接覆盖。
- `permissions`：按本次确认的授权更新（主机侧语义）。

**权限语义收紧**：`lan_peers.permissions` 统一解释为「**本机授予对端的权限**」，只在服务端鉴权（`auth_peer` 后的 `use_cache` / `sync_history` 检查）使用。客户端侧「是否使用对端缓存 / 是否同步」改由全局配置 `auto_cache_accel` / `auto_sync` 控制（手机端本来就用这两个全局开关，默认 true，行为不变）。这样双向配对同一行记录时两个方向互不污染。

### 3.4 发现与多实例

- `lan.discover` 返回前过滤 `hostId == 本机 deviceId`，避免 PC 同时做 Hub 时扫到自己。
- `lan.discover` 参数新增可选 `port`（缺省为 `config.discovery_port`）：真实局域网用默认 47891 即可；同机多实例冒烟/调试时，PC-B 可指定探测 PC-A 的发现端口（例如 47991），双方无需改全局配置。
- 同机两个 Hub 各自绑定自己的发现端口即可；跨机默认同端口不冲突（各自独立主机）。
- Windows 防火墙：PC-A 首次监听仍需放行入站 TCP `47890` / UDP `47891`（PC-B 作为纯客户端出站无需入站规则）。设置页沿用现有提示文案。

---

## 4. 取片与供片链路

### 4.1 客户端选源（`pf-lan/src/client.rs`）

```rust
/// 可作为加速来源的对端：本机持有其 token（canPull）
fn pull_peers(svc: &LanService) -> Vec<LanPeerRow> {
    let mut peers: Vec<LanPeerRow> = svc
        .engine.store().lan_list_peers().unwrap_or_default()
        .into_iter()
        .filter(|p| load_peer_secret(&svc.data_root, &p.id).is_some())
        .collect();
    // 在线优先（45s 内见到），其次最近见到
    let now = now_ms();
    peers.sort_by_key(|p| {
        let online = p.last_seen_at.is_some_and(|t| now.saturating_sub(t) < PEER_ONLINE_MS);
        (!online, std::cmp::Reverse(p.last_seen_at.unwrap_or(0)))
    });
    peers
}

fn choose_peer(svc: &LanService) -> Option<LanPeerRow> {
    if !svc.config_snapshot().auto_cache_accel { return None; }
    pull_peers(svc).into_iter().next()
}
```

- `push_loop` / `pull_loop` 遍历 `pull_peers`，门控改为全局 `cfg.auto_sync`；心跳 `ping` 成功照旧 `lan_touch_peer` 并更新 `client.online_peer`。
- `sessions` 缓存键由 `url` 改为 `(peer_id, url)`，避免切换/多对端时把 A 的会话 id 发给 B（触发 410 或会话错配）。
- `ensure_session`、`fetch_segment`、`hint_playhead`、`close_task` 的请求与状态码处理不变（425/404 未命中、410 重建一次、401/403 回退、传输失败计数熔断）。
- **后台预取的等待优化（P62-A 加固项）**：`fetch_on_sources` 的 3000ms 等待在「对端有任务但尚未缓存」时会拖慢 PC 自身预取。客户端对同一 URL 记录最近一次 425 未命中时间，5s 内的后续请求把 `waitMs` 降到 150ms（仍由 Hub 的 `wait_ms` 上限约束，不需要协议改动），命中或会话重建后恢复；代理热路径仍保持 600ms。
- 引擎不需要改动注入逻辑（PC 端已注入 `PeerClient`）；`pf-core` 不需要平台分叉。

### 4.2 供片侧与统计（`pf-lan/src/hub.rs`、`service.rs`）

- Hub 的 `peer_session_create / playhead / seg / status / delete` 逻辑不变。
- 新增供片计数（内存态，随本次运行累计）：
  - `LanService` 增加 `serve: Mutex<ServeState>`：`total_hits`、`total_bytes`、`sessions: HashMap<sid, (hits, bytes)>`。
  - `peer_session_seg` 在 `engine.read_segment` 命中并返回字节时累加 `total_*` 与当前会话的 `served_hits / served_bytes`；会话过期/删除（`cleanup_sessions`、`peer_session_delete`、`peer_remove`、`hub::stop`）时同步清理 per-session 计数（总累计保留）。
  - `PeerSession` 可不加字段，统计放在 `ServeState`，避免 Hub 锁内耗时。
- `lan.status.cache` 保留现有客户端字段（`hits/misses/bytesSaved` = 本机作为客户端从对端取片的命中；PC 未配对来源时为 0，手机端语义不变），新增：
  - `serve: { hits, bytes }`：本机作为服务端向对端提供分片的总量；
  - `sessions[].servedHits / servedBytes`：各会话已服务分片数与字节数；`sessions[].deviceName` 可前端按 `deviceId` 从 `peers` 映射，不必后端冗余。
- PC 设置页统计文案分开：「本机加速（来自对端）」与「向对端提供（供片）」，不再混用。

### 4.3 每任务加速统计与调试抽屉

- `pf-engine` 的 `ProxyStat` 增加 `peer_hits: u64`、`peer_bytes: u64`（`serde(rename_all="camelCase")` → `peerHits / peerBytes`）。
- `peer_fetch_segment(task_id, seg, wait_ms)` 命中记录 `record_peer_hit(bytes)`（全局 `PeerStats`）的同时，向 `pstats[task_id]` 累加 `peer_hits / peer_bytes`；`ProxyStat` 已有 600ms 周期广播（`push_proxy_stats`），前端 `player.ts` 已接收 `proxy.stats`，无需新增事件。
- 桌面播放页调试抽屉（`PlayerView.vue` L3482-3485 的「代理命中 / 回源」行之后）增加一行：「局域网加速：命中 N 次 · 节省 X MB」（仅 `peerHits > 0` 或 `peerBytes > 0` 时显示），数据直接取 `store.proxyStats`。
- 任务列表「来自局域网加速」徽标：P61-D 遗留项（同时覆盖服务端的「手机加速」辅助任务）留到 P62-C 评估，不在本期范围。

### 4.4 回退与熔断（沿用并复核）

| 场景 | 行为 |
|---|---|
| 对端已缓存 | `read_segment` 命中立即返回，客户端落盘（HLS 明文 / MP4 块校验长度一致）并记账 `peerHits` |
| 对端未缓存但有任务 | Hub 在其任务窗口内等待至 `waitMs` 后返回 425；客户端按未命中处理并回退源站（不计熔断失败） |
| 对端无任务且允许辅助 | Hub 异步创建辅助任务（`assist_mode` 为 `stream|precache`），手机/PC 客户端都会把 `playheadSeq` 随首建会话带上，驱动对端围绕播放头预热 |
| 对端离线 / 拒绝连接 | 连续 3 次传输失败熔断 15s，期间零额外延迟直接回退源站；恢复后自动解除 |
| 会话过期 / 任务被删 | 410 → 清掉 `(peerId, url)` 映射并重建一次会话 |
| 任务被删除/结束 | `close_task(url)` 通知对端 DELETE 会话 |
| live 任务 | `peer_fetch_segment` 直接返回 None（保持 P61 语义） |
| URL 不一致 | 仅精确 URL 匹配；匹配不上不加速、不跨源混拼 |

---

## 5. RPC 与共享类型扩展（仅增量、向后兼容）

### 5.1 无新增 RPC 方法

| RPC | 本次变化 |
|---|---|
| `lan.status` | 返回体增量字段：`peers[].canPull`、`peers[].canServe`；`cache.serve {hits, bytes}`；`cache.sessions[].servedHits / servedBytes`；其余字段不变 |
| `lan.discover` | 入参新增可选 `port`（默认 `discoveryPort`）；结果过滤本机 `deviceId` |
| `lan.pair.connect` / `lan.pair.approve` / `lan.pair.start` / `lan.pair.cancel` | 不变（PC 与手机同流程） |
| `lan.peer.update` / `lan.peer.remove` / `lan.sync.now` | 不变；PC 端作为客户端同样可解绑来源与触发同步 |
| `lan.config.get/set` | 不变，复用 `autoSync`、`autoCacheAccel` 作为客户端开关 |

### 5.2 通知

- 不新增通知类型。`lan.status.changed` 的载荷随 `status` 自动带上新字段；供片命中不逐片推事件（避免刷屏），设置页已有 4s 轮询兜底；会话创建/删除/配对/心跳状态变化照旧触发 `emit_status`。
- `lan.history.updated`、`lan.pair.incoming` 不变；PC 作为客户端与另一台电脑同步历史时，PC 的 `history.ts` 已监听并自动刷新。

### 5.3 `packages/shared/src/index.ts`

```ts
export interface LanPeer {
  // ...现有字段
  /** 本机持有对端 token，可用对端缓存加速/同步（P62） */
  canPull?: boolean
  /** 对端持有本机 token，可使用本机缓存/同步（P62） */
  canServe?: boolean
}

export interface LanCacheSession {
  // ...现有字段
  servedHits?: number
  servedBytes?: number
}

export interface LanStatus {
  cache: {
    hits: number
    misses: number
    bytesSaved: number
    assistEnabled: boolean
    assistMode: string
    sessions: LanCacheSession[]
    /** P62 本机作为服务端向对端供片累计 */
    serve?: { hits: number; bytes: number }
  }
  // ...
}

export interface ProxyStat {
  cacheHits: number
  originFetches: number
  bytesServed: number
  /** P62 其中来自局域网 Peer 的命中次数 / 字节数 */
  peerHits?: number
  peerBytes?: number
}
```

字段全部可选/增量，Android 端不读取也不受影响。

---

## 6. 存储层改造（`pf-engine/src/lan_store.rs`）

- **不新增表/列**；沿用 `lan_peers` 与 `lan/peers/<id>.json`。
- 新增 `lan_upsert_pull_peer(peer_id, name, platform, cert_fp, cert_hex, addresses)`（供 `poll_pair` 使用）：
  - 不存在：INSERT `role='host'`、默认权限；
  - 已存在：更新 `name/platform/role='host'`、非空 `cert_fp/cert_hex`、地址合并去重；保留 `token_hash` 与 `permissions`。
- 调整 `lan_upsert_peer`（主机侧 `approve_pair` 使用）的冲突更新：
  - `cert_fp/cert_hex` 新值为空保留旧值；
  - `addresses` 合并去重（新地址优先保留顺序）；
  - `permissions` 按传入更新。
- `lan_list_peers` 返回值已含 `role/cert/addresses`；`service.rs` 组装 `status_json` 时为每个 peer 计算 `canPull`（secret 文件存在）与 `canServe`（`lan_peer_token_hash` 非空），不新增查询接口也可（对端数量个位数，逐条查询开销可忽略）。
- 单测：名册合并（证书保留、地址合并、权限保留）、能力派生（仅 secret / 仅 hash / 两者都有）。

---

## 7. 桌面端设计（PC 端）

### 7.1 设置页「设备与互联」（`SettingsView.vue`）

PC 视图（`!isAndroid`）在现有 Hub 两栏 `lan-grid` 基础上重排为四块，复用现有 `stores/lan.ts` 动作与 `lan.*` 通知/轮询，不新增 store 逻辑之外的耦合：

1. **待确认请求卡片**（现有）：文案由「手机请求关联」改为「设备请求关联」，展示 `platform`（`windows` / `android`）与地址。
2. **本机互联（服务端）**（现有卡片，保留）：互联开关、监听地址/端口、监听失败提示、配对码与倒计时、防火墙提示；文案补充「已关联的手机或其他电脑可使用本机缓存加速与同步」。
3. **加速来源（客户端）**（新增，复用手机端 §7.2 的交互形态）：
   - 已关联来源摘要：`sourcePeers` 第一个（在线/最近）的名称、平台、在线状态、最近同步时间、待同步条数；
   - 开关：`使用对端缓存加速`（`autoCacheAccel`）、`自动同步观看记录`（`autoSync`）；
   - 按钮：`立即同步`（`lan.sync.now`）、`解除关联`（`lan.peer.remove`，二次确认）；
   - 客户端统计：`命中 N 次 · 未命中 M 次 · 节省 X MB`（来自 `lanCache.hits/misses/bytesSaved`，说明「由对端加速本机」）；
   - 配对区：`扫描局域网`（`lan.discover`，过滤自身；多来源时列表点选自动填地址）+ 手动地址/端口 + 6 位配对码 + `关联来源电脑`（`lan.pair.connect`）；等待确认提示（`sync.clientPending`）与错误提示（`sync.pairingError`）。
4. **加速与同步（服务端）**（现有卡片，拆出统计口径）：保留「允许手机使用本机缓存加速」与「自动预缓存档位」；统计改为 `向对端提供 N 片 · 已发送 X MB`（`cache.serve`），下方列出 `cache.sessions`：对端设备名、片名、进度 `done/total`、`已服务 servedHits 片 / servedBytes`、播放头 `playhead`。
5. **已关联设备**（现有列表升级）：
   - 每台设备显示能力徽标：`可作为加速源`（canPull）、`可使用本机缓存`（canServe），两者都有显示 `双向`；
   - 权限开关（同步记录 / 缓存加速）仅对 `canServe` 的设备显示（它们由本机签发 token 鉴权）；对仅 `canPull` 的来源电脑只显示「解除关联」；
   - 在线绿点 / 最后在线时间 / 地址不变。

`stores/lan.ts` 增量 getter：`sourcePeers`（`peers.filter(p => p.canPull)`）、`servePeers`（`peers.filter(p => p.canServe)`）、`serve`（`status.cache.serve ?? {hits:0, bytes:0}`）。`SettingsView.vue` 现有函数 `onLanDiscover / onLanPickHost / onLanConnect / onLanSyncNow / onLanRemovePeer / onLanPhoneToggle` 直接复用（`onLanPhoneToggle` 更名或复用为通用客户端开关处理）。

布局：沿用 `.lan-grid`（宽屏两列、<1100px 单列堆叠）；手机端 `v-if="isAndroid"` 分支不动，避免 Android 回归。

### 7.2 播放页调试抽屉（`PlayerView.vue`）

- 在「代理命中 / 回源」之后增加：

```html
<div v-if="store.proxyStats?.peerBytes" class="kv pstat">
  <span class="k">局域网加速</span>
  <span class="mono">{{ store.proxyStats.peerHits }} 次 · {{ fmtBytes(store.proxyStats.peerBytes) }}</span>
</div>
```

- 仅在当前任务发生过 Peer 命中时出现；不新增 RPC、不新增 store 字段（`store.proxyStats` 已含新字段）。

---

## 8. 默认值与开关

1. PC 端同时支持 Hub 与客户端，两者开关独立；Hub 默认仍关闭（不监听任何端口）。
2. PC 配对为来源客户端后，`autoCacheAccel`、`autoSync` 默认开启（与 P61 §11 一致），可在「加速来源」卡片随时关闭。
3. 多来源时 v1 选择「在线优先、其次最近见到」的单个对端；对端离线/熔断时回退源站，不自动尝试其他对端（P62-C 做多对端）。
4. 超时与熔断沿用：代理热路径 600ms、后台预取 3000ms（含 425 负缓存优化）、3 次传输失败熔断 15s。
5. 端口沿用 47890（TCP/TLS）与 47891（UDP 发现）；配置项不改名。

---

## 9. 工程改造清单

| 模块 / 文件 | 改动 |
|---|---|
| `apps/core/crates/pf-lan/src/client.rs` | `host_peers/choose_peer` → 基于 token 文件的 `pull_peers` + 在线优先 + 全局 `auto_cache_accel` 门控；同步循环改遍历 `pull_peers` 并用全局 `auto_sync`；`sessions` 键改 `(peerId,url)`；`poll_pair` 改调 `lan_upsert_pull_peer`；可选 425 负缓存缩短 waitMs |
| `apps/core/crates/pf-lan/src/service.rs` | `LanService` 增 `ServeState`；`status_json` 增 `canPull/canServe`、`cache.serve`、会话 `servedHits/servedBytes`；`lan.discover` 支持可选 `port` 并过滤自身 `deviceId`；`peer_remove`/`hub::stop` 清理 ServeState 会话项 |
| `apps/core/crates/pf-lan/src/hub.rs` | `peer_session_seg` 命中时累计供片统计；`cleanup_sessions`/`peer_session_delete` 清理会话计数；`approve_pair` 与 `lan_upsert_peer` 的合并语义配合；确认无平台分叉 |
| `apps/core/crates/pf-lan/src/discovery.rs` | `probe` 增可选排除 `device_id`（或在 service 层过滤，二选一，设计取 service 层过滤更小改动） |
| `apps/core/crates/pf-engine/src/lan_store.rs` | 新增 `lan_upsert_pull_peer`；调整 `lan_upsert_peer` 冲突更新（证书保留、地址合并）；单测 |
| `apps/core/crates/pf-engine/src/lib.rs` | `ProxyStat` 增 `peer_hits/peer_bytes`；`peer_fetch_segment` 命中时同步累加 `pstats[task_id]`；单测覆盖统计 |
| `apps/core/crates/pf-core/src/lib.rs` | 无需改动（`lan.*` 已转发、事件已透传、PC 端已注入 `PeerClient`） |
| `packages/shared/src/index.ts` | `LanPeer` 增 `canPull/canServe`；`LanStatus.cache` 增 `serve`、会话增 `servedHits/servedBytes`；`ProxyStat` 增 `peerHits/peerBytes` |
| `apps/desktop/src/renderer/src/stores/lan.ts` | 增 getter：`sourcePeers / servePeers / serve`；复用现有动作 |
| `apps/desktop/src/renderer/src/components/SettingsView.vue` | PC 端「设备与互联」四块重构（本机互联 / 加速来源 / 加速与同步 / 已关联设备）；确认卡片文案通用化；手机端分支不动 |
| `apps/desktop/src/renderer/src/components/PlayerView.vue` | 调试抽屉增加「局域网加速」行 |
| `apps/core/scripts/smoke-lan-pc.mjs`（新） | 双 PC 内核（Hub + Client 双角色）回环冒烟；`pnpm smoke:lan` 保持原 18 项回归 |
| `package.json`（根） | 新增脚本 `smoke:lan:pc`（如沿用现有脚本命名风格） |
| `docs/P61-...md` | 头部补一条指向 P62 的关联说明（仅在实施时同步） |

> 不需要改 Tauri 命令/权限与前端 RPC 桥；所有能力收敛在 `pf-core` + 渲染层现有 `player.rpc`。

---

## 10. 分阶段实施与验收

### P62-A 内核与协议（PC 作为客户端 + 供片统计）

交付：`pf-lan` 选源/能力判定/发现过滤/名册合并/供片统计、`pf-engine` 每任务 Peer 统计、`shared` 类型、`smoke-lan-pc.mjs`。

验收（`node apps/core/scripts/smoke-lan-pc.mjs`，同机两个独立 `pf-core` 实例模拟 PC-A / PC-B）：

1. **能力与配对**：A 开启 Hub 并生成配对码；B `lan.discover`（指定 A 的发现端口）返回 A 且不含自身；B `pair.connect` → A 收到待确认 → `approve` → 双方名册在线；B 侧 A 的 `canPull=true, canServe=false`，A 侧 B 的 `canServe=true, canPull=false`。
2. **缓存加速取片**：A 整集预缓存 `url1` → 重置源站计数 → B 创建同 URL 任务（stream）→ B 分片推进 ≥3 且源站 `/hls1` 命中为 0；B `lan.status.cache.hits > 0`、`bytesSaved > 0`；A `lan.status.cache.serve.hits > 0`、`bytes > 0`，会话出现 B 且 `servedHits > 0`。
3. **自动辅助**：A 无该 URL 任务（assist 开启）→ B 起播 `url3` → A 自动创建辅助任务并按 B 的 `playheadSeq` 预热。
4. **离线回退**：关闭 A → B 新任务 `url2` 回退源站成功推进；B 状态 `onlinePeer` 清空，不卡死（熔断期内不加额外延迟）。
5. **历史同步**：A 写历史 → B 自动出现；B 改进度/删除 → A 自动同步（PC↔PC 与 P61 同语义）。
6. **双向配对**：A 也向 B 配对一次 → 双方 `canPull && canServe` 均为 true；各自 `cert_hex/cert_fp` 未丢、权限未被重置、`addresses` 含双方地址；双向都能取到对端缓存。
7. **负缓存/超时（加固项）**：对端有会话但未缓存时，B 后台预取连续未命中不出现每片 3s 级停顿（采样确认额外延迟受控）。
8. 单测：`cargo test -p pf-engine -p pf-lan -p pf-core` 全绿（含名册合并、能力派生、统计累加）。
9. 回归：`pnpm smoke:lan`（18/18）、`pnpm smoke`（46/46）、`pnpm typecheck`、`pnpm --filter @polyframe/desktop build`、`cargo build --release -p pf-core` 全绿。

### P62-B 桌面端界面与可观测性

交付：设置页四块重构、加速来源配对流程、客户端/服务端统计、设备能力徽标、调试抽屉「局域网加速」行。

验收：

- 类型检查与构建通过；用两个内核实例 + 浏览器预览或两台电脑实测：
  - PC-B 设置页显示「加速来源」，扫描/手动地址输入配对码 → 等待确认 → PC-A 确认 → B 显示来源在线、同步时间；A 的「已关联设备」出现 B 且带「可使用本机缓存」徽标，B 侧来源电脑带「可作为加速源」徽标；
  - B 播放 A 已缓存的同 URL 任务：调试抽屉「局域网加速」命中数与节省流量递增；B 设置页「本机加速」统计递增，A 设置页「向对端提供」与会话统计递增；
  - 关闭 B 的「使用对端缓存加速」后不再走对端（源站命中恢复）；解绑后双方名册移除、请求 401；
  - 手机端（Android）「设备与互联」界面与行为保持原样，P61 真机流程回归不破。

### P62-C 后续可选（不在本期）

- 手机作为 Hub 反向供片（Android 端加「本机互联」开关 + 配对确认）；
- 多对端并行取片与调度（在线多来源按速度/成本分配）；
- 客户端延迟统计（`PeerStats` 增加 `avgLatencyMs/lastLatencyMs`）与调试面板展示；
- 任务列表来源徽标（「来自手机加速」/「局域网加速中」）；
- 二维码配对、mDNS、防火墙/AP 隔离诊断面板、跨重启统计持久化。

---

## 11. 风险与对策

| 风险 | 影响 | 对策 |
|---|---|---|
| 双向配对时名册整行覆盖，丢证书/权限 | 单向或双向能力失效 | `lan_upsert_pull_peer` 保留 token_hash/permissions；`lan_upsert_peer` 证书保留、地址合并；单测 + 冒烟 6 |
| `role` / `permissions` 双语义冲突 | 客户端误判可用对端或主机鉴权错误 | 能力由凭据派生；`permissions` 仅表示「本机授予对端」，客户端开关走全局 `autoCacheAccel/autoSync` |
| PC 同时给手机供片又从另一 PC 取片，带宽/磁盘竞争 | 本机播放或供片抖动 | v1 单对端 + 熔断 + 可关；遵循既有优先级调度；后续可加对端带宽上限 |
| 后台预取对端未缓存时每片等 3000ms | PC 自身预取变慢 | 425 负缓存（5s 内将 waitMs 降到 150ms）+ 熔断；必要时 P62-C 调策略 |
| 发现结果包含自身 / 同机双实例端口冲突 | 误配对或扫描失败 | 结果按 `deviceId` 过滤自身；`lan.discover` 可选 `port`；跨机默认端口不变 |
| PC 上加速统计恒为 0 被当成故障 | 误判加速未生效 | 客户端统计与供片统计拆字段、拆文案；冒烟断言两端统计 |
| Windows 防火墙拦截入站 | 另一 PC 发现到但连不上 | 复用现有提示与手动地址兜底；客户端出站无需规则 |
| 对 P61 手机链路回归 | 既有功能不可用 | 手机端代码与 UI 不改；能力判定覆盖手机 row（有 secret 即 canPull）；冒烟 18 项与 46 项回归门禁 |
| 安全（越权取片/中间人） | 局域网数据泄漏 | 不新增免鉴权接口；TLS 证书固定 + Bearer + 逐设备权限与即时吊销；token 不写日志；只按精确 URL 取片 |

---

## 12. 待确认事项

1. 双向加速的配对交互：v1 按「需要双向时两方向各配一次」处理（本方案默认），是否需要在 P62-B 增加一键「双向关联」？——建议放 P62-C。
2. PC 作为客户端时是否要限制「仅当前正在播放的任务走对端，后台预取不取对端」？——本方案与 P61 手机端一致（代理与后台预取都优先对端），靠负缓存与熔断控制成本。
3. 手机反哺 PC（手机作为 Hub）的排期，建议放在 P62-C 与 Android 端改动一起做。

> 确认结论（本期）：不做一键双向关联（需要双向时两方向各配一次）；PC 后台预取走对端（与手机端一致，代理+worker 均优先对端）；手机反哺 PC 放后续（Android 端本期不改）。

---

## 13. 实施与验证记录（P62-A / P62-B）

### 13.1 内核与协议（P62-A）

| 文件 | 实际改动 |
|---|---|
| `apps/core/crates/pf-engine/src/lan_store.rs` | 新增 `lan_upsert_pull_peer`（插入 role=host 默认权限；冲突时更新名称/平台/role、补齐非空证书、地址新置前合并去重，保留 `token_hash` 与 `permissions`）；`lan_upsert_peer` 冲突时证书空值保留旧值、地址「已有+追加新」合并去重、permissions 按传入更新；新增 `merge_addresses` 与 3 个名册合并单测 |
| `apps/core/crates/pf-engine/src/lib.rs` | `ProxyStat` 增 `peer_hits/peer_bytes`（camelCase → `peerHits/peerBytes`）；`peer_fetch_segment` 命中同步累计 `pstats[task_id]`；新增 `stat_peer_hit` 与单测；新增 `push_proxy_stats_throttled`（每任务 300ms 频控）与单测 `proxy_stats_event_emitted_and_throttled` |
| `apps/core/crates/pf-proxy/src/lib.rs` | 代理命中/回源（分片与虚拟文件两路）后调用 `push_proxy_stats_throttled`，使 `online` 模式/无 worker 任务也能刷新调试抽屉 |
| `apps/core/crates/pf-lan/src/identity.rs` | 新增 `peer_has_pull_secret`（secret 文件存在且 token 非空）作为 canPull 判定 |
| `apps/core/crates/pf-lan/src/client.rs` | `host_peers` → `pull_peers`（持有 secret 的对端，在线优先+最近见到）；`choose_peer` 改由全局 `auto_cache_accel` 门控；同步/推送循环遍历 `pull_peers` 且门控用全局 `auto_sync`；`sessions` 键改 `(peerId, url)`；`last_425` 负缓存（5s 内后续后台预取 waitMs→150ms，代理 600ms 保持，命中/重建恢复）；`poll_pair` 改调 `lan_upsert_pull_peer`；`close_task` 按 `(peerId,url)` 清理并通知对应对端；心跳/同步区分 401/403 与网络失联（标记失效、即时离线、写入 `sync_error`），错误文案统一为「对端」 |
| `apps/core/crates/pf-lan/src/service.rs` | 新增 `ServeState`（总 hits/bytes + 每会话）与 `serve_record/serve_drop_sessions`；`status_json` 输出 `peers[].canPull/canServe/authError`、`cache.serve {hits,bytes}`、会话 `servedHits/servedBytes`；`ClientState` 新增 `offline_peers/auth_failed` 与标记/恢复方法（即时覆盖 45s 在线 TTL）；`lan.discover` 支持可选 `port` 并过滤自身 deviceId；`peer.remove` 清理该对端会话供片计数、客户端负缓存与失效状态；新增能力派生与对端状态恢复单测 |
| `apps/core/crates/pf-lan/src/hub.rs` | `peer_session_seg` 缓存命中累计供片统计；会话过期/删除/任务移除/停止监听时清理 per-session 计数（总累计保留） |
| `apps/core/crates/pf-lan/src/discovery.rs` | `probe` 应答过滤 `host_id == 本机 deviceId` |
| `packages/shared/src/index.ts` | 增量类型：`LanPeer.canPull/canServe/authError`、`LanCacheSession.servedHits/servedBytes`、`LanStatus.cache.serve`、`ProxyStat.peerHits/peerBytes` |
| `apps/core/scripts/smoke-lan-pc.mjs`（新增） | 双 PC 内核回环冒烟 31 项，覆盖 §10 验收 1-7 及 online 纯代理 ProxyStats 推送；根 `package.json` 新增 `smoke:lan:pc` |

### 13.2 桌面端（P62-B）

| 文件 | 实际改动 |
|---|---|
| `apps/desktop/src/renderer/src/stores/lan.ts` | 新增 getters：`sourcePeers / servePeers / serve`；其余动作复用 |
| `apps/desktop/src/renderer/src/components/SettingsView.vue` | PC 端「设备与互联」重排为：待确认请求（文案通用化「设备请求关联」，可当场勾选「允许同步观看记录 / 允许使用本机缓存加速」并随 approve 下发）→ 本机互联（服务端）→ 加速来源（客户端：来源摘要/同步与加速开关/本机加速统计/扫描与 6 位配对码配对）→ 加速与同步（服务端：供片统计 + 会话已服务片数/字节/播放头）→ 已关联设备（能力徽标：可作为加速源 / 可使用本机缓存 / 双向 / 已失效；权限开关仅 canServe 显示）；对端解绑/拒绝访问时来源与设备行显示「已失效」徽标与重新配对提示；手机端 `v-if="isAndroid"` 分支未改动 |
| `apps/desktop/src/renderer/src/components/PlayerView.vue` | 调试抽屉在「代理命中 / 回源」后新增「局域网加速：N 次 · X」行（`store.proxyStats.peerBytes > 0` 时显示）；流量总量使用新增 `fmtTraffic`（KB/MB/GB），避免复用带宽格式化 `fmtBytes`（KB/s） |

### 13.3 验证结果

| 验证项 | 结果 |
|---|---|
| `cargo test -p pf-engine -p pf-lan -p pf-core -p pf-proxy` | 通过（pf-engine 72 项含名册合并/Peer 统计/代理事件频控；pf-lan 2 项能力派生与对端状态恢复；pf-proxy 8 项；pf-core 通过） |
| `cargo build --release -p pf-core` | 通过 |
| `node apps/core/scripts/smoke-lan-pc.mjs`（`pnpm smoke:lan:pc`） | **36/36 通过**（能力/发现过滤/配对、缓存加速源站 0 命中与两端统计、online 任务纯代理取片命中对端并推送 ProxyStats、自动辅助预热、双向配对保留授权与证书及地址、反向取片、负缓存 3.8s 完成 8 片、PC↔PC 历史同步、多来源按延迟择优与主来源离线自动切换、延迟统计、全来源离线清空 onlinePeer/activePeerId） |
| `pnpm smoke:lan` | **18/18 通过**（P61 手机↔电脑链路零回归） |
| `pnpm smoke` | **46/46 通过** |
| `pnpm -r typecheck` / `pnpm --filter @polyframe/desktop build` | 均通过（shared + desktop tsc/vue-tsc 无错误；vite 构建成功） |
| 双内核 + 浏览器端到端界面联调（临时脚本，未入库） | **26/26 通过**：Vite + Puppeteer 双页面分别经 HTTP/SSE 桥接两个真实 `pf-core`（PC-A Hub / PC-B Client），实际点击 PC 端设置页完成——四块渲染与空态；A 勾选开启互联/显示配对码；B 扫描发现 A 自动填地址并输入配对码发起；A 确认卡片展示权限勾选，取消「允许同步观看记录」后批准 → 主机侧授权落库为 `syncHistory=false, useCache=true`，B 界面正确显示 403 同步拒绝提示且来源仍在线可用；B 端显示来源与客户端开关、A 端显示能力徽标与主机侧权限开关、B 端无主机侧权限开关；A 预缓存后 B 同片取片源站分片命中 0，B 界面刷新「命中 N 次 · 节省」，A 界面刷新「向对端提供 N 片 / 已服务 N 片」；B 关闭「使用对端缓存加速播放」后新任务回退源站且对端命中不增长、重开生效；真实 `proxy.stats` 事件（peerHits=27 / peerBytes=1769472）驱动播放页调试抽屉显示「局域网加速 27 次 · 1.7 MB」且与实时 store 一致（无真实源统计时用占位源展示面板）；A 解绑后旧 token 请求 401，B 立即感知来源离线 + `authError` 失效提示 + `onlinePeer` 清空，B 界面显示「已失效」与重新配对提示；B 解除关联回到空态；双页面无渲染/控制台错误 |

> 说明：本地已用「双真实内核 + 浏览器端到端点击」覆盖 PC 端界面/交互/统计/解绑链路；真机 Android 回归、两台实体电脑跨机发现（含 Windows 防火墙首次放行弹窗）建议按 §10 再做一次人工确认。

### 13.4 缺口补齐记录（后续补强）

| 缺口 | 补齐方式 |
|---|---|
| 配对确认时不能当场授权 | PC 端确认卡片新增「允许同步观看记录 / 允许使用本机缓存加速」勾选，默认全开；`onLanApprove` 随 `lan.pair.approve` 下发 `permissions`，批准后重置默认 |
| `online` 模式/纯代理任务不推送 `ProxyStats` | `TaskManager` 新增 `push_proxy_stats_throttled`（每任务 300ms 频控），`pf-proxy` 在分片与虚拟文件命中/回源后调用；无 worker 也能刷新「代理命中/回源」与「局域网加速」行 |
| 解绑后对端无感知、离线状态滞后 45s | `ClientState` 新增 `offline_peers` / `auth_failed`：心跳或同步网络失败立即标离线；401 标失效并提示「对端已解除关联（401），请解除关联后重新配对」；403 仅提示同步拒绝不标离线；`lan.status.peers[]` 增 `authError`，心跳恢复/重新配对/删除对端时清除；界面显示「已失效」徽标与提示 |
| 同步拒绝提示不全、文案未通用化 | `push_loop` 非 2xx 与网络错误写入 `sync_error`（401 标失效、403 提示检查对端授权）；客户端错误文案统一为「对端」 |

> 后续跟进：P63 已补齐「多来源按实测延迟择优 / 主来源故障自动切换、按 peer 熔断、`avgLatencyMs/lastLatencyMs` 延迟统计及设置页/调试抽屉展示」（详见 §13.5）。
>
> 仍保留为后续（P62-C/P64）的能力：手机作 Hub 反向供片、一键双向关联、二维码/mDNS/防火墙诊断、任务来源徽标、跨重启持久化、远程解绑通知（当前为本机解绑即时吊销 + 对端 401 失效提示，需对端手动解除关联）、未命中/被拒绝次数细分与多对端并行聚合带宽。

### 13.5 P63 多来源调度与延迟统计（已实施）

- **多来源候选与择优**：`candidate_peers` 过滤持有 secret、非失效、非失联、未熔断的来源；排序为在线优先 → 已知平均延迟升序（未知排后）→ 最近见到；`choose_peer` 取首位，`lan.status.sync.activePeerId` 暴露当前生效来源。
- **故障切换与按 peer 熔断**：`ClientState.peer_failures / breaker_until / peer_latency` 改为按 peer 维度；`fetch_segment` 顺序尝试候选来源：425/404 继续下一来源（后续来源短探测 ≤200ms、最近 425 则 150ms），401 标失效并继续，403 仅短熔断该来源 5s，传输失败标失联并计 3 次/15s 熔断；同步循环网络失败仅对单来源 3s 退避；`last_hint` 改为 `(peerId, url)` 分别节流；`peer.remove` 只清理目标对端的会话/熔断/延迟。
- **延迟统计**：`pf-lan` 实测成功取片网络耗时（毫秒向上取整、最小 1），`PeerStats` 与 `ProxyStat` 增 `avgLatencyMs / lastLatencyMs`（以及每任务 `peerAvgLatencyMs / peerLastLatencyMs`，EWMA 0.8/0.2）；`lan.status.cache` 与 `peers[]` 输出全局与单来源延迟。
- **界面**：PC 设置页「加速来源」优先展示当前生效来源并标注（多来源时），本机加速统计显示平均/最近延迟；已关联设备行显示来源实测延迟与「当前生效」徽标；播放页调试抽屉「局域网加速」行追加平均延迟；Android 端界面不改。
- **验证**：`cargo test -p pf-engine -p pf-lan -p pf-core -p pf-proxy` 通过；`smoke-lan-pc` **36/36**；`smoke:lan` **18/18**；`smoke` **46/46**；`pnpm -r typecheck`、桌面构建通过；双内核浏览器联调 **28/28**（含设置页/调试抽屉延迟展示）。
