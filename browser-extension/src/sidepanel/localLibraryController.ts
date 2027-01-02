import { formatBytes } from '../../../protocol/ts/fileNaming'
import { describeNativeBridgeError } from '../shared/bridgeCopy'
import type { BgNativeListResponse, NativeBridgeStatus, NativeDbItemSummary, NativeDbStats } from '../shared/messages'

export const LOCAL_LIBRARY_PAGE_SIZE = 50
export const LOCAL_LIBRARY_MAX_REFRESH_WINDOW = 250

export type LocalLibraryRefreshTrigger = 'tab' | 'manual' | 'filter' | 'search' | 'db_changed' | 'reset'

export interface LocalLibraryFilter {
  query: string
  kind: string
}

export interface LocalLibraryListRequest extends LocalLibraryFilter {
  offset?: number
  limit?: number
  includeStats?: boolean
}

export type LocalLibraryEmptyStateKind = 'loading' | 'disconnected' | 'error' | 'empty_library' | 'zero_match'

export interface LocalLibraryEmptyState {
  kind: LocalLibraryEmptyStateKind
  title: string
  hint: string
  showReset: boolean
}

export interface LocalLibraryStateSnapshot {
  loading: boolean
  loadingMore: boolean
  hasLoadedOnce: boolean
  connected: boolean
  items: NativeDbItemSummary[]
  totalMatched: number
  hasMore: boolean
  nextOffset: number
  stats: NativeDbStats | null
  filter: LocalLibraryFilter
  lastStatus: NativeBridgeStatus | null
  errorMessage: string | null
  loadMoreError: string | null
  technicalDetails: string[] | null
  requestSeq: number
  trigger: LocalLibraryRefreshTrigger | null
}

export interface LocalLibraryStatusResponse {
  ok: boolean
  status?: NativeBridgeStatus
}

export interface LocalLibraryTransport {
  getStatus: () => Promise<LocalLibraryStatusResponse | undefined>
  listItems: (request: LocalLibraryListRequest) => Promise<BgNativeListResponse | undefined>
}

export interface LocalLibraryControllerCallbacks {
  onStateChange: (snapshot: LocalLibraryStateSnapshot) => void
  onStatusUpdate?: (status: NativeBridgeStatus) => void
  onUserMessage?: (message: string) => void
}

export function normalizeLocalLibraryFilter(filter: Partial<LocalLibraryFilter>): LocalLibraryFilter {
  return {
    query: (filter.query || '').trim(),
    kind: filter.kind || 'all'
  }
}

export function hasActiveLocalLibraryFilter(filter: LocalLibraryFilter): boolean {
  return filter.query.trim().length > 0 || (filter.kind !== '' && filter.kind !== 'all')
}

export function resolveLocalLibraryEmptyState(snapshot: LocalLibraryStateSnapshot): LocalLibraryEmptyState {
  if (snapshot.loading && snapshot.items.length === 0) {
    return {
      kind: 'loading',
      title: '正在加载本地资料库…',
      hint: '正在与 ClipRelay 桌面端同步最新记录。',
      showReset: false
    }
  }

  if (!snapshot.connected) {
    const copy = describeNativeBridgeError(snapshot.lastStatus)
    return {
      kind: 'disconnected',
      title: copy.emptyTitle,
      hint: copy.emptyHint,
      showReset: false
    }
  }

  if (snapshot.errorMessage) {
    return {
      kind: 'error',
      title: '暂时无法读取本地资料库',
      hint: '请确认 ClipRelay 桌面端正常运行，然后点击「刷新」重试。',
      showReset: false
    }
  }

  if (hasActiveLocalLibraryFilter(snapshot.filter)) {
    return {
      kind: 'zero_match',
      title: '当前筛选条件下没有匹配的记录',
      hint: '未找到匹配当前搜索词或分类的本地资料库记录，可调整条件或一键重置筛选。',
      showReset: true
    }
  }

  return {
    kind: 'empty_library',
    title: '本地资料库还没有保存的记录',
    hint: '在 ClipRelay 桌面端粘贴或拖入代码、图片或文件后，即可在此快速搜索并一键注入 AI 对话。',
    showReset: false
  }
}

export interface LocalLibraryAnnouncement {
  politeness: 'polite' | 'assertive'
  text: string
}

export interface LocalLibraryRowActionLabels {
  inject: string
  load: string
}

export function formatLocalLibraryCountLabel(snapshot: LocalLibraryStateSnapshot): string {
  if (snapshot.loading) {
    return snapshot.hasLoadedOnce ? '本地库记录 · 刷新中…' : '本地库记录 · 加载中…'
  }
  if (!snapshot.connected) {
    return '本地库记录 · 未连接'
  }
  if (snapshot.errorMessage) {
    return '本地库读取失败'
  }
  if (!snapshot.hasMore) {
    return `本地库记录 · ${snapshot.items.length} 条`
  }
  const total = Math.max(snapshot.totalMatched, snapshot.items.length)
  if (total > snapshot.items.length) {
    return `本地库记录 · 已加载 ${snapshot.items.length} / ${total} 条`
  }
  return `本地库记录 · ${snapshot.items.length} 条`
}

export function formatLocalLibraryDbMeta(snapshot: LocalLibraryStateSnapshot): string | null {
  if (!snapshot.connected && !snapshot.loading) {
    return '等待连接'
  }
  if (snapshot.connected && !snapshot.loading && snapshot.errorMessage) {
    return '读取失败'
  }
  if (snapshot.stats) {
    return `总计 ${snapshot.stats.total_items} 条 · ${formatBytes(snapshot.stats.total_stored_bytes)}`
  }
  return null
}

export function formatLocalLibraryAnnouncement(snapshot: LocalLibraryStateSnapshot): LocalLibraryAnnouncement | null {
  if (snapshot.loading || snapshot.items.length > 0) {
    return null
  }
  const emptyState = resolveLocalLibraryEmptyState(snapshot)
  if (emptyState.kind === 'loading') {
    return null
  }
  const text = `${emptyState.title}。${emptyState.hint}`
  return {
    politeness: emptyState.kind === 'error' ? 'assertive' : 'polite',
    text
  }
}

export function formatLocalLibraryRowActionLabels(title: string, redactSecrets: boolean): LocalLibraryRowActionLabels {
  const normalizedTitle = title.trim() || '未命名记录'
  return {
    inject: redactSecrets ? `脱敏注入 ${normalizedTitle}` : `注入 ${normalizedTitle}`,
    load: `将 ${normalizedTitle} 加载到工作台`
  }
}

export class LocalLibraryQueryController {
  private latestSeq = 0
  private state: LocalLibraryStateSnapshot = {
    loading: false,
    loadingMore: false,
    hasLoadedOnce: false,
    connected: false,
    items: [],
    totalMatched: 0,
    hasMore: false,
    nextOffset: 0,
    stats: null,
    filter: { query: '', kind: 'all' },
    lastStatus: null,
    errorMessage: null,
    loadMoreError: null,
    technicalDetails: null,
    requestSeq: 0,
    trigger: null
  }

  constructor(
    private readonly transport: LocalLibraryTransport,
    private readonly callbacks: LocalLibraryControllerCallbacks
  ) {}

  getSnapshot(): LocalLibraryStateSnapshot {
    return {
      ...this.state,
      items: this.state.items.slice(),
      filter: { ...this.state.filter },
      stats: this.state.stats ? { ...this.state.stats } : null,
      lastStatus: this.state.lastStatus ? { ...this.state.lastStatus } : null,
      technicalDetails: this.state.technicalDetails ? this.state.technicalDetails.slice() : null
    }
  }

  applyExternalStatus(status: NativeBridgeStatus): boolean {
    if (this.latestSeq > 0) return false
    this.state = {
      ...this.state,
      connected: status.connected,
      lastStatus: status
    }
    this.callbacks.onStatusUpdate?.(status)
    return true
  }

  private isLatest(seq: number): boolean {
    return seq === this.latestSeq
  }

  private commit(patch: Partial<LocalLibraryStateSnapshot>): void {
    this.state = {
      ...this.state,
      ...patch
    }
    this.callbacks.onStateChange(this.getSnapshot())
  }

  async refresh(options: {
    trigger: LocalLibraryRefreshTrigger
    filter: LocalLibraryFilter
    silent?: boolean
  }): Promise<boolean> {
    const seq = ++this.latestSeq
    const filter = normalizeLocalLibraryFilter(options.filter)
    const silent = options.silent ?? options.trigger !== 'manual'
    const shouldCheckStatus = options.trigger === 'manual' || !this.state.connected
    const sameFilter = filter.query === this.state.filter.query && filter.kind === this.state.filter.kind
    const refreshLimit =
      options.trigger === 'db_changed' && sameFilter && this.state.items.length > LOCAL_LIBRARY_PAGE_SIZE
        ? Math.min(this.state.items.length, LOCAL_LIBRARY_MAX_REFRESH_WINDOW)
        : LOCAL_LIBRARY_PAGE_SIZE

    this.commit({
      loading: true,
      loadingMore: false,
      filter,
      errorMessage: null,
      loadMoreError: null,
      technicalDetails: null,
      requestSeq: seq,
      trigger: options.trigger
    })

    try {
      if (shouldCheckStatus) {
        const statusRes = await this.transport.getStatus()
        if (!this.isLatest(seq)) return false

        const status = statusRes?.status
        if (status) {
          this.callbacks.onStatusUpdate?.(status)
        }
        if (!status?.connected) {
          this.commit({
            loading: false,
            loadingMore: false,
            hasLoadedOnce: true,
            connected: false,
            items: [],
            totalMatched: 0,
            hasMore: false,
            nextOffset: 0,
            stats: null,
            lastStatus: status ?? { connected: false },
            errorMessage: null,
            technicalDetails: null
          })
          return true
        }
        this.state = {
          ...this.state,
          connected: true,
          lastStatus: status
        }
      }

      const listRes = await this.transport.listItems({
        ...filter,
        offset: 0,
        limit: refreshLimit,
        includeStats: true
      })
      if (!this.isLatest(seq)) return false

      if (!listRes?.ok) {
        await this.handleListFailure(seq, listRes?.error, silent)
        return this.isLatest(seq)
      }

      const pageItems = Array.isArray(listRes.items) ? listRes.items : []
      const seen = new Set<string>()
      const dedupedItems: NativeDbItemSummary[] = []
      for (const item of pageItems) {
        if (item && typeof item.id === 'string') {
          if (seen.has(item.id)) continue
          seen.add(item.id)
        }
        dedupedItems.push(item)
      }
      const nextOffset =
        typeof listRes.nextOffset === 'number' && Number.isFinite(listRes.nextOffset)
          ? listRes.nextOffset
          : pageItems.length
      const hasMore = listRes.hasMore === true && nextOffset > 0 && pageItems.length > 0
      const totalMatched =
        typeof listRes.totalMatched === 'number' && Number.isFinite(listRes.totalMatched)
          ? listRes.totalMatched
          : Math.max(dedupedItems.length, nextOffset)

      this.commit({
        loading: false,
        loadingMore: false,
        hasLoadedOnce: true,
        connected: true,
        items: dedupedItems,
        totalMatched,
        hasMore,
        nextOffset,
        stats: listRes.stats ?? this.state.stats,
        errorMessage: null,
        technicalDetails: null
      })
      return true
    } catch (err) {
      if (!this.isLatest(seq)) return false
      const rawDetail = err instanceof Error ? err.message : String(err)
      if (!shouldCheckStatus) {
        await this.handleListFailure(seq, rawDetail, silent)
        return this.isLatest(seq)
      }
      const failedStatus: NativeBridgeStatus = {
        connected: false,
        diagnosticDetail: rawDetail
      }
      this.callbacks.onStatusUpdate?.(failedStatus)
      this.commit({
        loading: false,
        loadingMore: false,
        hasLoadedOnce: true,
        connected: false,
        items: [],
        totalMatched: 0,
        hasMore: false,
        nextOffset: 0,
        stats: null,
        lastStatus: failedStatus,
        errorMessage: null,
        technicalDetails: ['连接状态：通信异常', `诊断详情：${rawDetail}`]
      })
      return true
    }
  }

  async loadMore(): Promise<boolean> {
    if (this.state.loading || this.state.loadingMore || !this.state.connected || !this.state.hasMore) {
      return false
    }
    const seq = this.latestSeq
    const filter = { ...this.state.filter }
    const offset = this.state.nextOffset

    this.commit({
      loadingMore: true,
      loadMoreError: null
    })

    try {
      const listRes = await this.transport.listItems({
        ...filter,
        offset,
        limit: LOCAL_LIBRARY_PAGE_SIZE,
        includeStats: false
      })
      if (!this.isLatest(seq)) return false

      if (!listRes?.ok) {
        await this.handleLoadMoreFailure(seq, listRes?.error)
        return false
      }

      const pageItems = Array.isArray(listRes.items) ? listRes.items : []
      const seen = new Set(this.state.items.map((item) => item.id))
      const merged = this.state.items.slice()
      for (const item of pageItems) {
        if (item && typeof item.id === 'string') {
          if (seen.has(item.id)) continue
          seen.add(item.id)
        }
        merged.push(item)
      }

      const nextOffset =
        typeof listRes.nextOffset === 'number' && Number.isFinite(listRes.nextOffset)
          ? listRes.nextOffset
          : offset + pageItems.length
      const hasMore = listRes.hasMore === true && nextOffset > offset && pageItems.length > 0
      const totalMatched =
        typeof listRes.totalMatched === 'number' && Number.isFinite(listRes.totalMatched)
          ? listRes.totalMatched
          : Math.max(this.state.totalMatched, merged.length)

      this.commit({
        loadingMore: false,
        loadMoreError: null,
        items: merged,
        totalMatched,
        hasMore,
        nextOffset,
        stats: listRes.stats ?? this.state.stats
      })
      return true
    } catch (err) {
      if (!this.isLatest(seq)) return false
      const rawDetail = err instanceof Error ? err.message : String(err)
      await this.handleLoadMoreFailure(seq, rawDetail)
      return false
    }
  }

  private async handleLoadMoreFailure(seq: number, rawError: string | undefined): Promise<void> {
    let fallbackStatus: NativeBridgeStatus | undefined
    try {
      const statusRes = await this.transport.getStatus()
      if (!this.isLatest(seq)) return
      fallbackStatus = statusRes?.status
    } catch (statusErr) {
      if (!this.isLatest(seq)) return
      const statusDetail = statusErr instanceof Error ? statusErr.message : String(statusErr)
      const disconnectedStatus: NativeBridgeStatus = {
        connected: false,
        diagnosticDetail: statusDetail || rawError
      }
      this.callbacks.onStatusUpdate?.(disconnectedStatus)
      this.commit({
        loading: false,
        loadingMore: false,
        hasLoadedOnce: true,
        connected: false,
        items: [],
        totalMatched: 0,
        hasMore: false,
        nextOffset: 0,
        stats: null,
        lastStatus: disconnectedStatus,
        errorMessage: null,
        loadMoreError: null,
        technicalDetails: ['连接状态：通信异常', `诊断详情：${disconnectedStatus.diagnosticDetail || '未知错误'}`]
      })
      return
    }

    if (fallbackStatus) {
      this.callbacks.onStatusUpdate?.(fallbackStatus)
    }

    if (!fallbackStatus?.connected) {
      const disconnectedStatus: NativeBridgeStatus = fallbackStatus ?? {
        connected: false,
        diagnosticDetail: rawError
      }
      if (!fallbackStatus) {
        this.callbacks.onStatusUpdate?.(disconnectedStatus)
      }
      this.commit({
        loading: false,
        loadingMore: false,
        hasLoadedOnce: true,
        connected: false,
        items: [],
        totalMatched: 0,
        hasMore: false,
        nextOffset: 0,
        stats: null,
        lastStatus: disconnectedStatus,
        errorMessage: null,
        loadMoreError: null,
        technicalDetails: null
      })
      return
    }

    const detail = rawError || '未知错误'
    this.commit({
      loadingMore: false,
      lastStatus: fallbackStatus,
      loadMoreError: detail,
      technicalDetails: rawError ? ['连接状态：分页读取异常', `诊断详情：${rawError}`] : this.state.technicalDetails
    })
    this.callbacks.onUserMessage?.('❌ 加载更多记录失败，请点击「重试加载」或刷新重试')
  }

  private async handleListFailure(seq: number, rawError: string | undefined, silent: boolean): Promise<void> {
    let fallbackStatus: NativeBridgeStatus | undefined
    try {
      const statusRes = await this.transport.getStatus()
      if (!this.isLatest(seq)) return
      fallbackStatus = statusRes?.status
    } catch (statusErr) {
      if (!this.isLatest(seq)) return
      const statusDetail = statusErr instanceof Error ? statusErr.message : String(statusErr)
      const disconnectedStatus: NativeBridgeStatus = {
        connected: false,
        diagnosticDetail: statusDetail || rawError
      }
      this.callbacks.onStatusUpdate?.(disconnectedStatus)
      this.commit({
        loading: false,
        loadingMore: false,
        hasLoadedOnce: true,
        connected: false,
        items: [],
        totalMatched: 0,
        hasMore: false,
        nextOffset: 0,
        stats: null,
        lastStatus: disconnectedStatus,
        errorMessage: null,
        technicalDetails: ['连接状态：通信异常', `诊断详情：${disconnectedStatus.diagnosticDetail || '未知错误'}`]
      })
      return
    }

    if (fallbackStatus) {
      this.callbacks.onStatusUpdate?.(fallbackStatus)
    }

    if (!fallbackStatus?.connected) {
      const disconnectedStatus: NativeBridgeStatus = fallbackStatus ?? {
        connected: false,
        diagnosticDetail: rawError
      }
      if (!fallbackStatus) {
        this.callbacks.onStatusUpdate?.(disconnectedStatus)
      }
      this.commit({
        loading: false,
        loadingMore: false,
        hasLoadedOnce: true,
        connected: false,
        items: [],
        totalMatched: 0,
        hasMore: false,
        nextOffset: 0,
        stats: null,
        lastStatus: disconnectedStatus,
        errorMessage: null,
        technicalDetails: null
      })
      return
    }

    const detail = rawError || '未知错误'
    this.commit({
      loading: false,
      loadingMore: false,
      hasLoadedOnce: true,
      connected: true,
      items: [],
      totalMatched: 0,
      hasMore: false,
      nextOffset: 0,
      stats: null,
      lastStatus: fallbackStatus,
      errorMessage: detail,
      technicalDetails: rawError ? ['连接状态：读取异常', `诊断详情：${rawError}`] : null
    })
    if (!silent) {
      this.callbacks.onUserMessage?.('❌ 暂时无法读取本地资料库，可展开「技术详情」查看原因')
    }
  }
}
