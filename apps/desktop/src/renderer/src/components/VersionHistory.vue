<script setup lang="ts">
/**
 * 近 5 期版本记录：逐版本展示发布时间与更新内容（默认展开最新一期），
 * 设置页「版本记录（回退）」与更新提醒弹窗共用；设置页可下载回退旧版本。
 */
import { computed, onMounted, ref, watch } from 'vue'
import { useUpdateStore, formatVersion } from '../stores/update'
import ReleaseNotes from './ReleaseNotes.vue'

const props = defineProps<{ allowInstall?: boolean }>()
const upd = useUpdateStore()
const expanded = ref('')
const loadError = ref('')

const busy = computed(
  () => ['applying', 'restart-required'].includes(upd.st.phase) || upd.downloading
)

function norm(tag?: string): string {
  return (tag ?? '').trim().replace(/^v+/i, '')
}

function isCurrent(tag: string): boolean {
  return norm(tag) === norm(upd.st.currentVersion)
}

function isLatest(tag: string): boolean {
  return !!upd.st.latest && upd.st.latest.tag === tag
}

function fmtDate(iso: string): string {
  return iso ? iso.slice(0, 10) : '—'
}

async function load(): Promise<void> {
  loadError.value = ''
  try {
    await upd.loadHistory()
  } catch (e) {
    loadError.value = (e as Error).message || '加载版本记录失败'
  }
}

watch(
  () => upd.st.history,
  (list) => {
    if (!list.some((r) => r.tag === expanded.value)) expanded.value = list[0]?.tag ?? ''
  },
  { immediate: true }
)

onMounted(() => {
  if (!upd.st.history.length) void load()
})

function toggle(tag: string): void {
  expanded.value = expanded.value === tag ? '' : tag
}

function install(tag: string): void {
  void upd.installVersion(tag)
}
</script>

<template>
  <div class="ver-history">
    <div v-if="upd.historyLoading && !upd.st.history.length" class="ver-state dim small">
      正在加载近 5 期版本…
    </div>
    <div v-else-if="loadError && !upd.st.history.length" class="ver-state">
      <span class="bad-text small">{{ loadError }}</span>
      <button class="ver-retry" type="button" @click="load">重试</button>
    </div>
    <template v-else>
      <article
        v-for="r in upd.st.history"
        :key="r.tag"
        class="ver-item"
        :class="{ open: expanded === r.tag }"
      >
        <header class="ver-head">
          <button
            class="ver-toggle"
            type="button"
            :aria-expanded="expanded === r.tag"
            @click="toggle(r.tag)"
          >
            <span class="ver-tag mono">{{ formatVersion(r.tag) }}</span>
            <span v-if="isCurrent(r.tag)" class="ver-badge current">当前版本</span>
            <span v-else-if="isLatest(r.tag)" class="ver-badge latest">最新</span>
            <span class="ver-date mono">{{ fmtDate(r.publishedAt) }}</span>
            <span class="ver-chev" :class="{ open: expanded === r.tag }" aria-hidden="true">
              <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">
                <path d="m6 9 6 6 6-6" />
              </svg>
            </span>
          </button>
          <button
            v-if="props.allowInstall"
            class="ver-install"
            type="button"
            :disabled="busy"
            @click="install(r.tag)"
          >
            下载此版本
          </button>
        </header>
        <div v-if="expanded === r.tag" class="ver-body">
          <ReleaseNotes :notes="r.notes" />
        </div>
      </article>
      <div v-if="!upd.st.history.length" class="ver-state dim small">
        暂无可显示的版本记录（或加载失败）
      </div>
    </template>
  </div>
</template>

<style scoped>
.ver-history {
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.ver-state {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  padding: 8px 0;
}
.ver-retry {
  padding: 2px 8px;
  border: 1px solid var(--line-2);
  border-radius: var(--r-sm);
  background: var(--panel-3);
  color: var(--text-dim);
  font-size: var(--fs-2xs);
  cursor: pointer;
}
.ver-retry:hover {
  border-color: var(--line-hover);
  color: var(--text);
}
.ver-item {
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--panel-2);
  overflow: hidden;
}
.ver-item.open {
  border-color: var(--accent-line);
}
.ver-head {
  display: flex;
  align-items: center;
  gap: var(--sp-2);
  padding-right: 8px;
}
.ver-toggle {
  flex: 1;
  min-width: 0;
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 10px;
  border: 0;
  background: transparent;
  color: var(--text);
  font: inherit;
  text-align: left;
  cursor: pointer;
}
.ver-toggle:hover {
  background: var(--panel-3);
}
.ver-toggle:focus-visible {
  outline: 2px solid var(--accent);
  outline-offset: -2px;
}
.ver-tag {
  font-size: var(--fs-xs);
  font-weight: 600;
  color: var(--text);
}
.ver-badge {
  flex: none;
  padding: 1px 7px;
  border-radius: var(--r-pill);
  font-size: 10px;
  line-height: 1.5;
}
.ver-badge.current {
  background: var(--ok-bg);
  color: var(--ok);
}
.ver-badge.latest {
  background: var(--accent-soft);
  color: var(--accent-ink);
}
.ver-date {
  color: var(--text-faint);
  font-size: var(--fs-2xs);
}
.ver-chev {
  display: inline-flex;
  margin-left: auto;
  color: var(--text-faint);
  transition: transform var(--t-fast, 0.16s) var(--ease, ease);
}
.ver-chev svg {
  width: 14px;
  height: 14px;
}
.ver-chev.open {
  transform: rotate(180deg);
}
.ver-install {
  flex: none;
  padding: 3px 10px;
  border: 1px solid var(--line-2);
  border-radius: var(--r-sm);
  background: var(--panel-3);
  color: var(--text-dim);
  font-size: var(--fs-2xs);
  cursor: pointer;
}
.ver-install:hover:not(:disabled) {
  border-color: var(--line-hover);
  background: var(--btn-hover);
  color: var(--text);
}
.ver-install:disabled {
  opacity: 0.5;
  cursor: not-allowed;
}
.ver-body {
  padding: 2px 12px 10px;
  border-top: 1px solid var(--line);
}
</style>
