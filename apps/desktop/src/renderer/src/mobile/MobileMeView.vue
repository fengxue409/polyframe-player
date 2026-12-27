<script setup lang="ts">
/**
 * P63 手机端「我的」：
 * - 放映厅首页：应用身份、与电脑的局域网搭档票据、设置/解析/网盘/磁力入口
 * - 数据全部来自现有 Pinia store 与内核 RPC，不新增后端能力
 */
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { getVersion } from '@tauri-apps/api/app'
import { useLanStore } from '../stores/lan'
import appIcon from '../assets/icon.png'

type MePane = 'settings' | 'parse' | 'netdisk' | 'magnet'
const emit = defineEmits<{ (e: 'open', pane: MePane, section?: string): void }>()

const lan = useLanStore()
const version = ref('')
const now = ref(Date.now())
let clock: ReturnType<typeof setInterval> | null = null
const syncing = ref(false)
const hint = ref('')

const TOOLS: Array<{ pane: MePane; title: string; desc: string; icon: string }> = [
  { pane: 'settings', title: '设置', desc: '外观、缓存、内容源、弹幕与更新', icon: 'sliders' },
  { pane: 'parse', title: '解析', desc: '粘贴网页或直链，应用内嗅探播放', icon: 'link' },
  { pane: 'netdisk', title: '网盘', desc: '登录网盘账号，浏览并播放文件', icon: 'cloud' },
  { pane: 'magnet', title: '磁力', desc: '添加 BT 任务，边下边播或离线缓存', icon: 'magnet' }
]

const pcPeers = computed(() => lan.pcPeers)
const primary = computed(() => pcPeers.value[0] ?? null)
const extraPeers = computed(() => pcPeers.value.slice(1))
const onlineCount = computed(() => pcPeers.value.filter((p) => p.online).length)
const cache = computed(() => lan.status?.cache ?? { hits: 0, misses: 0, bytesSaved: 0 })
const sync = computed(() => lan.status?.sync)
const pending = computed(() => sync.value?.pending ?? 0)

const lastSyncText = computed(() => {
  const ts = sync.value?.lastSyncAt
  if (!ts) return '尚未同步'
  const diff = Math.max(0, now.value - ts)
  if (diff < 60_000) return `${Math.max(1, Math.round(diff / 1000))} 秒前`
  if (diff < 3_600_000) return `${Math.round(diff / 60_000)} 分钟前`
  return `${Math.round(diff / 3_600_000)} 小时前`
})

function fmtBytes(n: number): string {
  if (!Number.isFinite(n) || n <= 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  let i = 0
  let v = n
  while (v >= 1024 && i < units.length - 1) {
    v /= 1024
    i++
  }
  return `${v >= 100 || i === 0 ? Math.round(v) : v.toFixed(1)} ${units[i]}`
}

onMounted(() => {
  lan.init()
  clock = setInterval(() => (now.value = Date.now()), 1000)
  void getVersion()
    .then((v) => (version.value = v))
    .catch(() => {})
})
onBeforeUnmount(() => {
  lan.stop()
  if (clock) clearInterval(clock)
  clock = null
})

async function syncNow(): Promise<void> {
  if (syncing.value) return
  syncing.value = true
  hint.value = ''
  try {
    await lan.syncNow()
    hint.value = '已请求电脑同步'
  } catch (e) {
    hint.value = (e as Error).message || '触发同步失败'
  } finally {
    syncing.value = false
    window.setTimeout(() => (hint.value = ''), 2600)
  }
}
</script>

<template>
  <div class="me-view">
    <header class="me-head">
      <img class="me-logo" :src="appIcon" alt="" />
      <div class="me-head-copy">
        <h1>聚影播放器</h1>
        <p>你的私人放映厅<template v-if="version"> · v{{ version }}</template></p>
      </div>
    </header>

    <!-- 放映搭档：局域网互联票据（PC 同款能力在手机端的入口与状态摘要） -->
    <section v-if="!lan.status" class="me-ticket is-empty is-loading" aria-busy="true">
      <span class="me-ticket-label">放映搭档</span>
      <h2>正在读取互联状态…</h2>
      <p class="me-empty-copy">稍候片刻，正在向内核查询已关联电脑与同步进度。</p>
    </section>

    <section v-else-if="primary" class="me-ticket is-paired" :class="{ 'is-online': primary.online }">
      <div class="me-ticket-top">
        <div class="me-ticket-peer">
          <span class="me-dot" :class="{ on: primary.online }" aria-hidden="true"></span>
          <div class="me-ticket-name">
            <span class="me-ticket-label">放映搭档</span>
            <h2>{{ primary.name }}</h2>
            <p>{{ primary.platform }} · {{ primary.address || primary.id }}</p>
          </div>
        </div>
        <span class="me-status" :class="{ on: primary.online }">{{ primary.online ? '在线' : '离线' }}</span>
      </div>

      <div class="me-ticket-sync">
        <span v-if="sync?.lastSyncAt">最近同步 {{ lastSyncText }}</span>
        <span v-else>尚未同步</span>
        <span v-if="pending > 0" class="me-pending">待同步 {{ pending }} 条</span>
        <span v-else-if="sync?.lastSyncAt">记录已对齐</span>
      </div>

      <div class="me-ticket-stats" aria-label="局域网加速统计">
        <div>
          <b>{{ cache.hits }}</b>
          <span>命中分片</span>
        </div>
        <div>
          <b>{{ cache.misses }}</b>
          <span>未命中</span>
        </div>
        <div>
          <b>{{ fmtBytes(cache.bytesSaved) }}</b>
          <span>已省流量</span>
        </div>
      </div>

      <p v-if="extraPeers.length" class="me-ticket-extra">
        另有 {{ extraPeers.length }} 台电脑已关联：{{ extraPeers.map((p) => p.name).join('、') }}
      </p>
      <p v-if="sync?.error && !primary.online" class="me-ticket-error" role="status">
        暂时连不上电脑，观看记录会在恢复连接后自动同步；播放会自动回退本机源站。
      </p>
      <p v-if="hint" class="me-ticket-hint" role="status">{{ hint }}</p>

      <div class="me-ticket-actions">
        <button class="me-btn primary" :disabled="syncing || !primary.online" @click="syncNow">
          {{ syncing ? '同步中…' : '立即同步' }}
        </button>
        <button class="me-btn" @click="emit('open', 'settings', 'sec-devices')">管理互联</button>
      </div>
    </section>

    <section v-else class="me-ticket is-empty">
      <span class="me-ticket-label">放映搭档</span>
      <h2>还没有关联电脑</h2>
      <p class="me-empty-copy">
        让手机和电脑连上同一个 Wi-Fi，在电脑端打开「设置 → 设备与互联」并显示配对码，这里填码关联后，观看记录会自动对齐，播放优先走电脑预缓存。
      </p>
      <div class="me-ticket-actions">
        <button class="me-btn primary" @click="emit('open', 'settings', 'sec-devices')">去关联电脑</button>
      </div>
    </section>

    <section class="me-tools" aria-label="放映工具">
      <div class="me-section-head">
        <h2>放映工具</h2>
        <span v-if="onlineCount > 0">电脑在线 · 加速可用</span>
        <span v-else>设置与工具都在这里</span>
      </div>
      <div class="me-tool-list">
        <button v-for="t in TOOLS" :key="t.pane" class="me-tool-row" @click="emit('open', t.pane)">
          <span class="me-tool-ico" aria-hidden="true">
            <svg v-if="t.icon === 'sliders'" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round">
              <path d="M4 7h10M18 7h2M4 12h2M10 12h10M4 17h6M14 17h6" />
              <circle cx="16" cy="7" r="2" /><circle cx="8" cy="12" r="2" /><circle cx="12" cy="17" r="2" />
            </svg>
            <svg v-else-if="t.icon === 'link'" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
              <path d="M10 14a4 4 0 0 0 5.7 0l2.6-2.6a4 4 0 0 0-5.7-5.7L11.5 6.8" />
              <path d="M14 10a4 4 0 0 0-5.7 0l-2.6 2.6a4 4 0 0 0 5.7 5.7l1.1-1.1" />
            </svg>
            <svg v-else-if="t.icon === 'cloud'" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
              <path d="M7 18.5h10.2a3.8 3.8 0 0 0 .6-7.55A5.6 5.6 0 0 0 7.3 9.4 4.6 4.6 0 0 0 7 18.5Z" />
              <path d="M12 11v4.5" /><path d="m10 13.5 2-2 2 2" />
            </svg>
            <svg v-else viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round">
              <path d="M5 6h5v5H5zM5 13h5v5H5z" fill="currentColor" stroke="none" />
              <path d="M13 5v9a5 5 0 0 0 5 5h1.5M16 16l-3 3 3 3" />
            </svg>
          </span>
          <span class="me-tool-copy">
            <b>{{ t.title }}</b>
            <small>{{ t.desc }}</small>
          </span>
          <svg class="me-chev" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.9" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
            <path d="m9 5 7 7-7 7" />
          </svg>
        </button>
      </div>
    </section>
  </div>
</template>

<style scoped>
.me-view {
  display: flex;
  flex-direction: column;
  gap: 16px;
  padding-bottom: 8px;
}

.me-head {
  display: flex;
  align-items: center;
  gap: 13px;
  padding: 6px 4px 2px;
}
.me-logo {
  width: 54px;
  height: 54px;
  border-radius: 15px;
  object-fit: cover;
  box-shadow: 0 10px 24px -12px rgb(0 0 0 / 0.8), 0 0 0 1px rgb(255 255 255 / 0.08);
}
.me-head-copy {
  min-width: 0;
}
.me-head h1 {
  margin: 0;
  font-size: 22px;
  font-weight: 700;
  letter-spacing: -0.02em;
  line-height: 1.2;
}
.me-head p {
  margin: 3px 0 0;
  font-size: 12px;
  color: var(--text-faint);
}

/* 放映搭档票据：左右半圆缺口 + 虚线分隔，作为手机端最鲜明的一处剧场符号 */
.me-ticket {
  position: relative;
  border-radius: 20px;
  padding: 16px;
  background:
    linear-gradient(135deg, color-mix(in srgb, var(--accent) 24%, var(--panel)) 0%, var(--panel) 56%, color-mix(in srgb, var(--gold) 7%, var(--panel)) 100%);
  border: 1px solid color-mix(in srgb, var(--accent) 28%, var(--line));
}
.me-ticket.is-paired {
  -webkit-mask:
    radial-gradient(circle at left center, transparent 11px, #000 11.5px) left / 51% 100% no-repeat,
    radial-gradient(circle at right center, transparent 11px, #000 11.5px) right / 51% 100% no-repeat;
  mask:
    radial-gradient(circle at left center, transparent 11px, #000 11.5px) left / 51% 100% no-repeat,
    radial-gradient(circle at right center, transparent 11px, #000 11.5px) right / 51% 100% no-repeat;
  border: 0;
  padding: 17px 18px 16px;
}
.me-ticket.is-empty {
  background: var(--panel);
  border: 1px dashed var(--line-2);
}
.me-ticket-top {
  display: flex;
  align-items: flex-start;
  justify-content: space-between;
  gap: 12px;
}
.me-ticket-peer {
  display: flex;
  align-items: flex-start;
  gap: 10px;
  min-width: 0;
}
.me-dot {
  width: 9px;
  height: 9px;
  margin-top: 7px;
  flex: none;
  border-radius: 50%;
  background: var(--text-faint);
}
.me-dot.on {
  background: var(--ok);
  box-shadow: 0 0 0 4px color-mix(in srgb, var(--ok) 18%, transparent);
}
.me-ticket-label {
  display: block;
  font-size: 11px;
  font-weight: 600;
  color: var(--accent-ink);
  letter-spacing: 0.06em;
}
.me-ticket.is-empty .me-ticket-label {
  color: var(--gold);
}
.me-ticket-name h2,
.me-ticket.is-empty h2 {
  margin: 2px 0 0;
  font-size: 19px;
  font-weight: 700;
  letter-spacing: -0.01em;
  line-height: 1.25;
  overflow-wrap: anywhere;
}
.me-ticket-name p,
.me-empty-copy {
  margin: 4px 0 0;
  font-size: 12px;
  line-height: 1.55;
  color: var(--text-dim);
  overflow-wrap: anywhere;
}
.me-empty-copy {
  margin-top: 8px;
  max-width: 34em;
}
.me-status {
  flex: none;
  padding: 4px 10px;
  border-radius: 999px;
  border: 1px solid var(--line-2);
  font-size: 11px;
  font-weight: 600;
  color: var(--text-dim);
  background: color-mix(in srgb, var(--panel-2) 60%, transparent);
}
.me-status.on {
  color: #fff;
  border-color: transparent;
  background: color-mix(in srgb, var(--ok) 72%, #0b1c14);
}
.me-ticket-sync {
  display: flex;
  flex-wrap: wrap;
  gap: 4px 12px;
  margin-top: 11px;
  padding-top: 10px;
  border-top: 1px dashed color-mix(in srgb, var(--text-faint) 40%, transparent);
  font-size: 11.5px;
  color: var(--text-dim);
}
.me-pending {
  color: var(--gold);
  font-weight: 600;
}
.me-ticket-stats {
  display: grid;
  grid-template-columns: repeat(3, minmax(0, 1fr));
  gap: 8px;
  margin-top: 12px;
}
.me-ticket-stats div {
  padding: 8px 9px;
  border-radius: 11px;
  background: color-mix(in srgb, var(--bg) 34%, transparent);
  border: 1px solid rgb(255 255 255 / 0.05);
}
.me-ticket-stats b {
  display: block;
  font-size: 15px;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  line-height: 1.3;
  color: var(--text);
}
.me-ticket-stats span {
  display: block;
  margin-top: 1px;
  font-size: 10.5px;
  color: var(--text-faint);
}
.me-ticket-extra,
.me-ticket-error,
.me-ticket-hint {
  margin: 10px 0 0;
  font-size: 11.5px;
  line-height: 1.5;
  color: var(--text-dim);
}
.me-ticket-error {
  color: var(--danger);
}
.me-ticket-hint {
  color: var(--ok);
}
.me-ticket-actions {
  display: flex;
  gap: 9px;
  margin-top: 13px;
}
.me-ticket.is-empty .me-ticket-actions {
  margin-top: 14px;
}
.me-btn {
  flex: 1;
  min-height: 44px !important;
  padding: 0 14px;
  border-radius: 12px;
  border: 1px solid var(--line-2);
  background: color-mix(in srgb, var(--panel-2) 62%, transparent);
  color: var(--text);
  font-size: 13px;
  font-weight: 600;
  transition: transform var(--t-fast) var(--ease), background var(--t-fast) var(--ease);
}
.me-btn:active:not(:disabled) {
  transform: scale(0.98);
}
.me-btn.primary {
  border-color: transparent;
  background: var(--accent);
  color: #fff;
}
.me-btn.primary:disabled {
  opacity: 0.5;
}

.me-tools {
  margin-top: 2px;
}
.me-section-head {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 10px;
  padding: 0 4px 9px;
}
.me-section-head h2 {
  margin: 0;
  font-size: 15px;
  font-weight: 700;
  letter-spacing: 0;
}
.me-section-head span {
  font-size: 11px;
  color: var(--text-faint);
}
.me-tool-list {
  border-radius: 18px;
  background: var(--panel);
  border: 1px solid var(--line);
  overflow: hidden;
}
.me-tool-row {
  display: flex;
  align-items: center;
  gap: 12px;
  width: 100%;
  min-height: 64px !important;
  padding: 11px 13px;
  border: 0;
  border-bottom: 1px solid var(--line);
  border-radius: 0;
  background: transparent;
  color: var(--text);
  text-align: left;
  justify-content: flex-start;
  box-shadow: none;
  transform: none !important;
}
.me-tool-row:last-child {
  border-bottom: 0;
}
.me-tool-row:active {
  background: var(--panel-3);
}
.me-tool-ico {
  flex: none;
  width: 38px;
  height: 38px;
  display: grid;
  place-items: center;
  border-radius: 11px;
  background: color-mix(in srgb, var(--accent) 14%, var(--panel-2));
  color: var(--accent-ink);
}
.me-tool-ico svg {
  width: 20px;
  height: 20px;
}
.me-tool-copy {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.me-tool-copy b {
  font-size: 14.5px;
  font-weight: 600;
}
.me-tool-copy small {
  font-size: 11.5px;
  line-height: 1.45;
  color: var(--text-faint);
}
.me-chev {
  flex: none;
  width: 17px;
  height: 17px;
  color: var(--text-faint);
}
</style>
