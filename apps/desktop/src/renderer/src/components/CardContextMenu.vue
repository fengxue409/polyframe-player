/**
 * 统一的卡片右键菜单（首页海报 / 收藏 / 继续观看 / 历史 共用）。
 *
 * 只负责呈现与交互：贴边收敛、Esc/Tab/方向键、点击外部/滚动/失焦关闭；
 * 具体动作由父组件按 `key` 处理，避免每个页面各写一套菜单。
 */
<script setup lang="ts">
import { nextTick, onBeforeUnmount, onMounted, ref, type Component } from 'vue'

export interface CardMenuAction {
  /** 动作标识；分隔线留空 */
  key: string
  label: string
  icon?: Component
  danger?: boolean
  /** 渲染成一条分隔线（label/key 可忽略） */
  divider?: boolean
}

const props = defineProps<{
  title: string
  subtitle?: string
  items: CardMenuAction[]
  x: number
  y: number
}>()

const emit = defineEmits<{ select: [key: string]; close: [restoreFocus: boolean] }>()

const el = ref<HTMLElement | null>(null)
const left = ref(props.x)
const top = ref(props.y)
/** 量完尺寸前先隐藏，避免出现在错误位置再跳一下 */
const placed = ref(false)

function clamp(): void {
  const node = el.value
  if (!node) return
  const inset = 8
  left.value = Math.max(inset, Math.min(props.x, window.innerWidth - node.offsetWidth - inset))
  top.value = Math.max(inset, Math.min(props.y, window.innerHeight - node.offsetHeight - inset))
  placed.value = true
}

function close(restoreFocus: boolean): void {
  emit('close', restoreFocus)
}

function onPointerDown(event: PointerEvent): void {
  if (!el.value?.contains(event.target as Node)) close(false)
}
function onScroll(): void {
  close(false)
}
function onResize(): void {
  close(false)
}
function onWindowBlur(): void {
  close(false)
}
function onFocusOut(event: FocusEvent): void {
  if (event.relatedTarget && !el.value?.contains(event.relatedTarget as Node)) close(false)
}
function onBackRequest(event: Event): void {
  event.preventDefault()
  close(true)
}

function onKey(event: KeyboardEvent): void {
  if (event.key === 'Escape') {
    event.preventDefault()
    event.stopPropagation()
    close(true)
    return
  }
  if (event.key === 'Tab') {
    close(true)
    return
  }
  if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) return
  const buttons = Array.from(el.value?.querySelectorAll<HTMLButtonElement>('button:not(:disabled)') ?? [])
  if (!buttons.length) return
  const current = buttons.findIndex((button) => button === document.activeElement)
  const next =
    event.key === 'Home'
      ? 0
      : event.key === 'End'
        ? buttons.length - 1
        : (current + (event.key === 'ArrowUp' ? -1 : 1) + buttons.length) % buttons.length
  event.preventDefault()
  buttons[next]?.focus({ preventScroll: true })
}

onMounted(async () => {
  await nextTick()
  clamp()
  await nextTick()
  el.value?.querySelector('button')?.focus({ preventScroll: true })
  document.addEventListener('pointerdown', onPointerDown, true)
  document.addEventListener('scroll', onScroll, true)
  window.addEventListener('resize', onResize)
  window.addEventListener('blur', onWindowBlur)
  window.addEventListener('pf-back-request', onBackRequest)
})

onBeforeUnmount(() => {
  document.removeEventListener('pointerdown', onPointerDown, true)
  document.removeEventListener('scroll', onScroll, true)
  window.removeEventListener('resize', onResize)
  window.removeEventListener('blur', onWindowBlur)
  window.removeEventListener('pf-back-request', onBackRequest)
})
</script>

<template>
  <Teleport to="body">
    <div
      ref="el"
      class="c-menu"
      role="menu"
      :aria-label="title"
      :style="{ left: left + 'px', top: top + 'px', visibility: placed ? 'visible' : 'hidden' }"
      @keydown="onKey"
      @focusout="onFocusOut"
      @contextmenu.prevent
    >
      <div class="c-menu-heading" aria-hidden="true">
        <strong>{{ title }}</strong>
        <span v-if="subtitle">{{ subtitle }}</span>
      </div>
      <template v-for="(item, i) in items" :key="item.key || 'divider-' + i">
        <div v-if="item.divider" class="c-menu-divider" role="separator"></div>
        <button
          v-else
          class="c-menu-item"
          :class="{ danger: item.danger }"
          type="button"
          role="menuitem"
          tabindex="-1"
          @click="emit('select', item.key)"
        >
          <component :is="item.icon" v-if="item.icon" />
          {{ item.label }}
        </button>
      </template>
    </div>
  </Teleport>
</template>

<style scoped>
.c-menu {
  position: fixed;
  z-index: 90;
  width: min(210px, calc(100vw - 16px));
  max-height: calc(100vh - 16px);
  overflow-y: auto;
  box-sizing: border-box;
  padding: 5px;
  border: 1px solid var(--line-2);
  border-radius: var(--r-md);
  background: var(--panel-2);
  color: var(--text);
  box-shadow: var(--shadow-3);
}
.c-menu-heading {
  display: grid;
  gap: 3px;
  padding: 7px 9px;
  color: var(--text-faint);
  font-size: var(--fs-2xs);
}
.c-menu-heading strong,
.c-menu-heading span {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.c-menu-heading strong {
  color: var(--text);
  font-size: var(--fs-xs);
}
.c-menu-item {
  display: flex;
  align-items: center;
  /* 全局 button 带 justify-content: center，这里必须显式靠左 */
  justify-content: flex-start;
  gap: 8px;
  width: 100%;
  padding: 7px 9px;
  border: 0;
  border-radius: var(--r-sm);
  background: transparent;
  color: inherit;
  font: inherit;
  font-size: var(--fs-xs);
  text-align: left;
  cursor: pointer;
}
.c-menu-item:hover,
.c-menu-item:focus-visible {
  outline: none;
  background: var(--accent-soft);
  color: var(--accent-ink);
}
.c-menu-item.danger {
  color: var(--danger);
}
.c-menu-item.danger:hover,
.c-menu-item.danger:focus-visible {
  background: var(--danger-bg);
  color: var(--danger);
}
.c-menu-item svg {
  flex: none;
  font-size: 15px;
}
.c-menu-divider {
  margin: 4px 3px;
  border-top: 1px solid var(--line);
}
</style>
