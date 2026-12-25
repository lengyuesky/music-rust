<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref, shallowRef } from 'vue'
import { NButton, NEmpty, NInput, NModal, NSpace, NSpin, NTag } from 'naive-ui'
import { api, ApiError, asApiError, searchStream } from '../api'
import type { Platform, Playlist, SearchLine, Track } from '../types'
import { notify, useTask } from '../state/tasks'
import { artists, duration, platformName } from '../utils/format'
import { replacementCandidates, trackReplacement } from '../utils/playlist'
import Cover from './Cover.vue'
import ErrorNotice from './ErrorNotice.vue'
import Glyph from './Glyph.vue'

const props = defineProps<{ playlist: Playlist; position: number; track: Track; platforms: Platform[] }>()
const emit = defineEmits<{ close: []; refresh: [] }>()
const { run, busy, error, retrySeconds } = useTask()
const filters = computed(() => [{ id: '', name: '全部平台' }, ...props.platforms])
const platform = ref('')
const query = ref(props.track.name)
const pending = ref(false)
const requestError = shallowRef<ApiError | null>(null)
const searchScope = ref<string | null>(null)
const lines = shallowRef<SearchLine<Track>[]>([])
const visibleLines = computed(() => lines.value.filter(line => !platform.value || line.platform === platform.value))
const searching = computed(() => pending.value && (!platform.value || !visibleLines.value.length))
const failedPlatforms = computed(() => visibleLines.value.filter(line => line.error).map(line => platformLabel(line.platform)))
const searchError = computed(() => {
  if (requestError.value) return requestError.value
  const failure = visibleLines.value[0]?.error
  if (!searching.value && failure && failedPlatforms.value.length === visibleLines.value.length) return new ApiError(failure)
  return null
})
const candidates = computed(() => replacementCandidates(props.track.id, platform.value, visibleLines.value.flatMap(line => line.items)))
const selectedId = ref('')
const selected = computed(() => candidates.value.find(item => item.id === selectedId.value))
const lifetime = new AbortController()
let request: AbortController | undefined

function platformLabel(id: string): string {
  return platformName(id, props.platforms.find(item => item.id === id)?.name)
}

function resetSearch(): void {
  request?.abort()
  selectedId.value = ''
  searchScope.value = null
  lines.value = []
  requestError.value = null
  pending.value = false
}

function selectPlatform(target: string): void {
  if (platform.value === target || busy.value) return
  platform.value = target
  selectedId.value = ''
  // 全平台搜索的结果可直接筛选，其余平台仍会陆续返回。
  if (searchScope.value !== '' || requestError.value) void search()
}

async function search(): Promise<void> {
  if (busy.value) return
  resetSearch()
  const keyword = query.value.trim()
  if (!keyword || !props.platforms.length) return
  searchScope.value = platform.value
  const platforms = platform.value ? [platform.value] : undefined
  const current = new AbortController()
  request = current
  pending.value = true
  try {
    await searchStream<Track>('tracks', { query: keyword, platforms, page: 1, limit: 20 }, line => {
      if (!current.signal.aborted) lines.value = [...lines.value, line]
    }, current.signal)
  } catch (cause) {
    if (!current.signal.aborted) requestError.value = asApiError(cause)
  } finally {
    if (!current.signal.aborted) pending.value = false
  }
}

async function save(): Promise<void> {
  const candidate = selected.value
  if (!candidate) return
  await api(`/library/playlists/${encodeURIComponent(props.playlist.id)}/tracks`, {
    method: 'PATCH', signal: lifetime.signal,
    body: trackReplacement(props.playlist, props.position, props.track, candidate),
  })
  if (lifetime.signal.aborted) return
  notify(`已更换为「${candidate.name}」 · ${platformLabel(candidate.platform)}`)
  emit('refresh')
}

onMounted(() => { void search() })
onUnmounted(() => {
  request?.abort()
  lifetime.abort()
})
</script>

<template>
  <n-modal show preset="card" title="更换歌曲" class="form-modal replacement-modal" :closable="!busy" :mask-closable="!busy"
    :close-on-esc="!busy" @update:show="value => { if (!value && !busy) emit('close') }">
    <div class="record original">
      <cover :target="{ trackId: track.id }" :size="46" :label="track.name" />
      <div class="metadata">
        <strong>{{ track.name }}</strong>
        <small class="muted">{{ artists(track) }}<template v-if="track.album?.name"> · {{ track.album.name }}</template></small>
      </div>
      <div class="source">
        <n-tag size="small" :bordered="false">{{ platformLabel(track.platform) }}</n-tag>
        <small v-if="track.durationMs" class="muted tabular">{{ duration(track.durationMs) }}</small>
      </div>
    </div>
    <n-empty v-if="!platforms.length" class="empty-state" description="暂无可用的搜索平台" />
    <template v-else>
      <form class="keyword" @submit.prevent="search()">
        <n-input v-model:value="query" clearable placeholder="搜索歌名或歌手" :disabled="busy"
          :input-props="{ 'aria-label': '搜索歌名或歌手' }" @update:value="resetSearch" />
        <n-button attr-type="submit" :disabled="busy || !query.trim()" :loading="searching">
          <template #icon><glyph name="search" :size="16" /></template>搜索
        </n-button>
      </form>
      <div v-if="platforms.length > 1" class="songlist-filter-row" role="group" aria-label="搜索平台">
        <button v-for="item in filters" :key="item.id" class="filter-pill" :class="{ selected: item.id === platform }"
          :aria-pressed="item.id === platform" :disabled="busy" @click="selectPlatform(item.id)">
          {{ platformName(item.id, item.name) }}
        </button>
      </div>
      <error-notice :error="searchError" />
      <small v-if="failedPlatforms.length && !searchError" class="muted" role="status">{{ failedPlatforms.join('、') }}搜索失败</small>
      <div v-if="candidates.length" :key="platform" class="choices" role="radiogroup" aria-label="选择新歌曲">
        <label v-for="item in candidates" :key="item.id" class="record choice" :class="{ chosen: selectedId === item.id }">
          <input v-model="selectedId" type="radio" name="replacement" :value="item.id" :disabled="busy" />
          <cover :target="{ trackId: item.id }" :size="36" label="" />
          <div class="metadata">
            <strong>{{ item.name }}</strong>
            <small class="muted">{{ artists(item) }}<template v-if="item.album?.name"> · {{ item.album.name }}</template></small>
          </div>
          <div class="source">
            <n-tag size="small" :bordered="false">{{ platformLabel(item.platform) }}</n-tag>
            <small v-if="item.durationMs" class="muted tabular">{{ duration(item.durationMs) }}</small>
          </div>
        </label>
      </div>
      <div v-else-if="searching" class="searching" role="status"><n-spin size="small" />正在搜索</div>
      <n-empty v-else-if="searchScope !== null && !searchError" class="empty-state" description="没有找到其他歌曲，请修改搜索词" />
      <error-notice :error="error" />
    </template>
    <template #footer>
      <n-space justify="end">
        <n-button :disabled="busy" @click="emit('close')">{{ platforms.length ? '取消' : '关闭' }}</n-button>
        <n-button v-if="error?.code === 'conflict'" type="primary" @click="emit('refresh')">刷新歌单</n-button>
        <n-button v-else-if="platforms.length" type="primary" :disabled="!selected || retrySeconds > 0" :loading="busy" @click="run(save)">确认更换</n-button>
      </n-space>
    </template>
  </n-modal>
</template>

<style scoped>
:global(.n-card.replacement-modal) { max-height: calc(100dvh - 32px); }
:global(.replacement-modal .n-card__content) { display: flex; flex-direction: column; min-height: 0; overflow-y: auto; }
:global(.replacement-modal .n-card__content > :not(.choices)) { flex-shrink: 0; }
.record { display: flex; align-items: center; gap: 10px; }
.original { padding-bottom: 16px; border-bottom: 1px solid var(--border); }
.metadata { flex: 1; min-width: 0; overflow-wrap: anywhere; }
.metadata strong { display: block; line-height: 1.45; }
.source { display: flex; flex-direction: column; align-items: flex-end; gap: 3px; max-width: 42%; }
.source .n-tag { max-width: 100%; }
.source :deep(.n-tag__content) { overflow: hidden; text-overflow: ellipsis; }
.keyword { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: 8px; margin-top: 16px; }
.searching { display: flex; align-items: center; justify-content: center; gap: 10px; padding: 32px 0; color: var(--muted); }
.choices { min-height: 72px; max-height: min(38vh, 336px); overflow-y: auto; margin-top: 12px; }
.choice { padding: 9px 8px; border: 1px solid transparent; border-radius: 10px; cursor: pointer; }
.choice input { margin: 0; accent-color: var(--accent); }
.choice:hover { background: var(--page); }
.choice.chosen { background: var(--wash); border-color: var(--accent); }
.choice:focus-within { border-color: var(--accent); }
@media (max-width: 420px) {
  .choice { gap: 8px; padding: 8px 4px; }
  .choice .cover { display: none; }
}
@media (max-height: 540px) {
  .choices { flex-shrink: 0; max-height: none; }
  :global(.replacement-modal .n-card__footer) { padding-top: 10px; }
}
</style>
