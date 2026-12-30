<script setup lang="ts">
/**
 * 版本更新说明渲染：把 GitHub Release body 的常见 Markdown 写法
 * （标题 / 无序与有序列表 / 行内加粗与代码 / 代码块）解析成安全的结构化文本，
 * 不使用 v-html。更新提醒弹窗、版本记录与设置页共用。
 */
import { computed } from 'vue'

const props = defineProps<{ notes?: string }>()

type BlockKind = 'heading' | 'bullet' | 'ordered' | 'text' | 'code'

interface Block {
  kind: BlockKind
  text: string
  marker?: string
}

interface Segment {
  text: string
  bold?: boolean
  code?: boolean
}

const blocks = computed<Block[]>(() => {
  const lines = (props.notes ?? '').replace(/\r\n?/g, '\n').split('\n')
  const out: Block[] = []
  let inCode = false
  let code: string[] = []
  for (const raw of lines) {
    const line = raw.replace(/\s+$/, '')
    if (/^\s*```/.test(line)) {
      if (inCode) {
        if (code.length) out.push({ kind: 'code', text: code.join('\n') })
        code = []
        inCode = false
      } else {
        inCode = true
      }
      continue
    }
    if (inCode) {
      code.push(raw)
      continue
    }
    if (!line.trim()) continue
    if (/^\s*([-*_])(\s*\1){2,}\s*$/.test(line)) continue
    const heading = /^#{1,6}\s+(.*)$/.exec(line)
    if (heading) {
      out.push({ kind: 'heading', text: heading[1].trim() })
      continue
    }
    const bullet = /^\s*[-*+]\s+(.*)$/.exec(line)
    if (bullet) {
      out.push({ kind: 'bullet', text: bullet[1].trim() })
      continue
    }
    const ordered = /^\s*(\d+)[.)]\s+(.*)$/.exec(line)
    if (ordered) {
      out.push({ kind: 'ordered', text: ordered[2].trim(), marker: `${ordered[1]}.` })
      continue
    }
    out.push({ kind: 'text', text: line.trim() })
  }
  if (inCode && code.length) out.push({ kind: 'code', text: code.join('\n') })
  return out
})

const inlineSegments = computed<Segment[][]>(() =>
  blocks.value.map((block) => (block.kind === 'code' ? [] : parseInline(block.text)))
)

function parseInline(text: string): Segment[] {
  const cleaned = text.replace(/\[([^\]]+)\]\(([^)]+)\)/g, '$1')
  const out: Segment[] = []
  const pattern = /\*\*([^*]+)\*\*|`([^`]+)`/g
  let last = 0
  for (const match of cleaned.matchAll(pattern)) {
    const index = match.index ?? 0
    if (index > last) out.push({ text: cleaned.slice(last, index) })
    if (match[1] !== undefined) out.push({ text: match[1], bold: true })
    else if (match[2] !== undefined) out.push({ text: match[2], code: true })
    last = index + match[0].length
  }
  if (last < cleaned.length) out.push({ text: cleaned.slice(last) })
  return out
}
</script>

<template>
  <div class="rel-notes">
    <template v-if="blocks.length">
      <template v-for="(block, i) in blocks" :key="i">
        <h5 v-if="block.kind === 'heading'" class="rn-heading">
          <template v-for="(seg, j) in inlineSegments[i]" :key="j">
            <strong v-if="seg.bold">{{ seg.text }}</strong>
            <code v-else-if="seg.code" class="rn-inline-code">{{ seg.text }}</code>
            <template v-else>{{ seg.text }}</template>
          </template>
        </h5>
        <div v-else-if="block.kind === 'bullet'" class="rn-item">
          <span class="rn-marker" aria-hidden="true">•</span>
          <span class="rn-text">
            <template v-for="(seg, j) in inlineSegments[i]" :key="j">
              <strong v-if="seg.bold">{{ seg.text }}</strong>
              <code v-else-if="seg.code" class="rn-inline-code">{{ seg.text }}</code>
              <template v-else>{{ seg.text }}</template>
            </template>
          </span>
        </div>
        <div v-else-if="block.kind === 'ordered'" class="rn-item">
          <span class="rn-marker rn-num" aria-hidden="true">{{ block.marker }}</span>
          <span class="rn-text">
            <template v-for="(seg, j) in inlineSegments[i]" :key="j">
              <strong v-if="seg.bold">{{ seg.text }}</strong>
              <code v-else-if="seg.code" class="rn-inline-code">{{ seg.text }}</code>
              <template v-else>{{ seg.text }}</template>
            </template>
          </span>
        </div>
        <pre v-else-if="block.kind === 'code'" class="rn-code">{{ block.text }}</pre>
        <p v-else class="rn-text rn-paragraph">
          <template v-for="(seg, j) in inlineSegments[i]" :key="j">
            <strong v-if="seg.bold">{{ seg.text }}</strong>
            <code v-else-if="seg.code" class="rn-inline-code">{{ seg.text }}</code>
            <template v-else>{{ seg.text }}</template>
          </template>
        </p>
      </template>
    </template>
    <p v-else class="rn-empty">本次更新暂无详细说明</p>
  </div>
</template>

<style scoped>
.rel-notes {
  font-size: var(--fs-2xs);
  line-height: 1.75;
  color: var(--text-dim);
  overflow-wrap: anywhere;
}
.rn-heading {
  margin: var(--sp-3) 0 var(--sp-1);
  font-size: var(--fs-xs);
  font-weight: 600;
  color: var(--text);
}
.rn-heading:first-child {
  margin-top: 0;
}
.rn-item {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  margin: 2px 0;
}
.rn-marker {
  flex: none;
  min-width: 10px;
  color: var(--accent);
  line-height: inherit;
}
.rn-num {
  min-width: 18px;
  font-variant-numeric: tabular-nums;
}
.rn-text {
  min-width: 0;
  white-space: pre-wrap;
}
.rn-paragraph {
  margin: 4px 0;
}
.rn-inline-code {
  padding: 0 4px;
  border-radius: 4px;
  background: var(--panel-3);
  color: var(--text);
  font-family: 'Cascadia Code', 'Cascadia Mono', Consolas, monospace;
  font-size: 0.94em;
}
.rn-code {
  margin: var(--sp-2) 0;
  padding: var(--sp-2) var(--sp-3);
  border: 1px solid var(--line);
  border-radius: var(--r-md);
  background: var(--panel-2);
  font-family: 'Cascadia Code', 'Cascadia Mono', Consolas, monospace;
  font-size: var(--fs-2xs);
  line-height: 1.6;
  white-space: pre-wrap;
  overflow-x: auto;
}
.rn-empty {
  margin: 0;
  color: var(--text-faint);
}
</style>
