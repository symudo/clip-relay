import { formatBytes } from '../../../protocol/ts/fileNaming'
import { formatTokens } from '../../../protocol/ts/tokenEstimator'
import { describeNativeBridgeError } from '../shared/bridgeCopy'
import { sendRuntimeMessage } from '../shared/browserApi'
import type {
  BgNativeExportResponse,
  BgNativeListResponse,
  NativeBridgeStatus,
  NativeDbItemSummary
} from '../shared/messages'
import { type RecoveryAttachment, reconstructNativeExportRecoveryPayload } from '../shared/recovery'
import type { ExtensionSettings } from '../shared/settings'
import { $, activateTab, setStatus } from './dom'
import { restoreFocusIfContained } from './focusHandoff'
import {
  formatLocalLibraryAnnouncement,
  formatLocalLibraryCountLabel,
  formatLocalLibraryDbMeta,
  formatLocalLibraryRowActionLabels,
  LocalLibraryQueryController,
  type LocalLibraryRefreshTrigger,
  type LocalLibraryStateSnapshot,
  resolveLocalLibraryEmptyState
} from './localLibraryController'
import { createPlainTextWorkbenchItem } from './plainTextController'
import { readWorkbenchZipFromBgResponse } from './transferController'
import type { WorkbenchItem, WorkbenchStore } from './workbenchStore'

export interface LocalLibraryViewDeps {
  isDemoMode: boolean
  store: WorkbenchStore
  getSettings: () => ExtensionSettings
  mergeIntoWorkbench: (incoming: WorkbenchItem[]) => number
  loadZipBytesIntoWorkbench: (zipBytes: Uint8Array, name: string) => Promise<void>
  clearRecoveryActions: () => void
  showRecoveryActions: (attachments: RecoveryAttachment[], summary: string, sourceLabel: string) => void
}

export interface LocalLibraryView {
  refresh: (trigger?: LocalLibraryRefreshTrigger, silent?: boolean) => Promise<void>
  applyExternalStatus: (status: NativeBridgeStatus) => void
  scheduleDbChangedRefresh: () => void
  bindEvents: () => void
}

interface LocalLibraryViewContext {
  deps: LocalLibraryViewDeps
  libController: LocalLibraryQueryController
  libExtensionId: string
  libRefreshTimer: ReturnType<typeof setTimeout> | null
  libSearchTimer: ReturnType<typeof setTimeout> | null
  libRenderedSeq: number
  libRenderedIds: string[]
}

function libKindLabel(kind: NativeDbItemSummary['kind']): string {
  switch (kind) {
    case 'archive':
      return '归档'
    case 'code':
      return '代码'
    case 'image':
      return '图片'
    case 'file':
      return '文件'
    default:
      return '文本'
  }
}

function libTintClass(kind: NativeDbItemSummary['kind']): string {
  switch (kind) {
    case 'archive':
    case 'code':
      return 'tint-blue'
    case 'image':
      return 'tint-teal'
    case 'file':
      return 'tint-amber'
    default:
      return 'tint-gray'
  }
}

function setLibraryTechnicalDetails(lines: string[]): void {
  const detailsBody = document.getElementById('lib-tech-details-body')
  if (!detailsBody) return
  detailsBody.textContent = lines.filter((line) => line.trim().length > 0).join('\n') || '暂无连接诊断信息'
}

function updateLibraryBridgeUi(ctx: LocalLibraryViewContext, status: NativeBridgeStatus): void {
  if (status.extensionId) {
    ctx.libExtensionId = status.extensionId
  }
  const pill = $('lib-bridge-pill')
  const textEl = $('lib-bridge-text')
  const hintEl = $('lib-setup-hint')
  if (status.connected) {
    pill.dataset.state = 'ready'
    const nextPillText = status.dbExists ? '已连接 ClipRelay 桌面端' : '已连接（等待首次保存内容）'
    if (textEl.textContent !== nextPillText) {
      textEl.textContent = nextPillText
    }
    hintEl.classList.add('hidden')
    const diagLines = [
      '连接状态：已连接',
      status.version ? `桌面端版本：${status.version}` : '',
      status.dbPath ? `本地资料库路径：${status.dbPath}` : '',
      status.extensionId ? `当前浏览器 ID：${status.extensionId}` : ''
    ]
    setLibraryTechnicalDetails(diagLines)
  } else {
    const copy = describeNativeBridgeError(status)
    pill.dataset.state = 'idle'
    if (textEl.textContent !== copy.pillText) {
      textEl.textContent = copy.pillText
    }
    hintEl.classList.remove('hidden')
    const diagLines = [
      '连接状态：未连接',
      status.errorCode ? `错误分类：${status.errorCode}` : '',
      status.diagnosticDetail || status.error ? `诊断详情：${status.diagnosticDetail || status.error}` : '',
      status.extensionId ? `当前浏览器 ID：${status.extensionId}` : ''
    ]
    setLibraryTechnicalDetails(diagLines)
  }
}

function cancelPendingLibrarySearchTimer(ctx: LocalLibraryViewContext): void {
  if (ctx.libSearchTimer !== null) {
    clearTimeout(ctx.libSearchTimer)
    ctx.libSearchTimer = null
  }
}

function resetLocalLibraryFilters(ctx: LocalLibraryViewContext): void {
  cancelPendingLibrarySearchTimer(ctx)
  const searchInput = $<HTMLInputElement>('lib-search-input')
  restoreFocusIfContained(document.getElementById('lib-item-list'), [searchInput])
  searchInput.value = ''
  $<HTMLSelectElement>('lib-kind-select').value = 'all'
  void refreshLocalLibrary(ctx, 'reset', true)
}

function renderLocalLibraryLoadingPlaceholder(listEl: HTMLElement): void {
  const placeholder = document.createElement('div')
  placeholder.className = 'lib-loading-placeholder'
  placeholder.setAttribute('aria-hidden', 'true')
  for (let i = 0; i < 3; i++) {
    const row = document.createElement('div')
    row.className = 'lib-skeleton-row'
    const tile = document.createElement('span')
    tile.className = 'lib-skeleton-tile'
    const lines = document.createElement('div')
    lines.className = 'lib-skeleton-lines'
    const titleLine = document.createElement('div')
    titleLine.className = 'lib-skeleton-line lib-skeleton-line-title'
    const metaLine = document.createElement('div')
    metaLine.className = 'lib-skeleton-line lib-skeleton-line-meta'
    lines.appendChild(titleLine)
    lines.appendChild(metaLine)
    row.appendChild(tile)
    row.appendChild(lines)
    placeholder.appendChild(row)
  }
  listEl.appendChild(placeholder)
}

function createLocalLibraryRowElement(ctx: LocalLibraryViewContext, item: NativeDbItemSummary): HTMLDivElement {
  const row = document.createElement('div')
  row.className = 'lib-item-row'
  row.dataset.itemId = item.id

  const main = document.createElement('div')
  main.className = 'lib-item-main'

  const tile = document.createElement('span')
  tile.className = `tile tile-sm ${libTintClass(item.kind)}`
  tile.textContent = item.kind === 'image' ? '图' : item.kind === 'file' ? '件' : item.kind === 'text' ? '文' : '档'

  const textBox = document.createElement('div')
  textBox.className = 'lib-item-text'

  const title = document.createElement('div')
  title.className = 'lib-item-title'
  title.title = item.title
  title.textContent = `${item.pinned ? '★ ' : ''}${item.title}`

  const meta = document.createElement('div')
  meta.className = 'lib-item-meta tabular'
  const tokenPart =
    typeof item.estimated_tokens === 'number' && item.estimated_tokens > 0
      ? ` · ${formatTokens(item.estimated_tokens)}`
      : ''
  meta.textContent = `${libKindLabel(item.kind)} · ${formatBytes(item.raw_size)} · ${item.file_count} 文件${tokenPart}`

  textBox.appendChild(title)
  textBox.appendChild(meta)
  main.appendChild(tile)
  main.appendChild(textBox)

  const actions = document.createElement('div')
  actions.className = 'lib-item-actions'

  const hasRedactedMarker = item.title.includes('[REDACTED:') || (item.preview_text ?? '').includes('[REDACTED:')
  const actionLabels = formatLocalLibraryRowActionLabels(item.title, hasRedactedMarker)
  const injectBtn = document.createElement('button')
  injectBtn.type = 'button'
  injectBtn.className = 'btn btn-primary btn-sm'
  injectBtn.dataset.redactSecrets = hasRedactedMarker ? '1' : '0'
  injectBtn.textContent = hasRedactedMarker ? '脱敏注入' : '注入'
  injectBtn.setAttribute('aria-label', actionLabels.inject)
  injectBtn.title = hasRedactedMarker
    ? '该条目含疑似密钥：出站自动脱敏后注入当前 AI 对话（不修改本地原件）'
    : '按当前还原模式直接注入当前 AI 对话'
  injectBtn.addEventListener('click', () => {
    void handleLocalLibraryExport(ctx, item, 'inject', injectBtn, injectBtn.dataset.redactSecrets === '1')
  })

  const loadBtn = document.createElement('button')
  loadBtn.type = 'button'
  loadBtn.className = 'btn btn-secondary btn-sm'
  loadBtn.textContent = '工作台'
  loadBtn.setAttribute('aria-label', actionLabels.load)
  loadBtn.title = '载入工作台预览、筛选文件或一键脱敏'
  loadBtn.addEventListener('click', () => {
    void handleLocalLibraryExport(ctx, item, 'workbench', loadBtn, false)
  })

  actions.appendChild(injectBtn)
  actions.appendChild(loadBtn)

  row.appendChild(main)
  row.appendChild(actions)
  return row
}

function syncLocalLibraryLoadMoreFooter(
  ctx: LocalLibraryViewContext,
  listEl: HTMLElement,
  snapshot: LocalLibraryStateSnapshot
): void {
  const existingFooter = listEl.querySelector<HTMLDivElement>('.lib-load-more-row')
  if (!snapshot.hasMore) {
    existingFooter?.remove()
    return
  }

  const remaining = Math.max(0, snapshot.totalMatched - snapshot.items.length)
  const label = snapshot.loadingMore
    ? '加载更多中…'
    : snapshot.loadMoreError
      ? '加载失败，点击重试'
      : remaining > 0
        ? `加载更多（剩余 ${remaining} 条）`
        : '加载更多'

  if (existingFooter) {
    const btn = existingFooter.querySelector<HTMLButtonElement>('#btn-lib-load-more')
    if (btn) {
      btn.disabled = snapshot.loadingMore
      btn.setAttribute('aria-busy', snapshot.loadingMore ? 'true' : 'false')
      btn.textContent = label
    }
    if (listEl.lastElementChild !== existingFooter) {
      listEl.appendChild(existingFooter)
    }
    return
  }

  const footer = document.createElement('div')
  footer.className = 'lib-load-more-row'
  const btn = document.createElement('button')
  btn.id = 'btn-lib-load-more'
  btn.type = 'button'
  btn.className = 'btn btn-secondary btn-sm lib-load-more-btn'
  btn.disabled = snapshot.loadingMore
  btn.setAttribute('aria-busy', snapshot.loadingMore ? 'true' : 'false')
  btn.textContent = label
  btn.addEventListener('click', () => {
    void ctx.libController.loadMore()
  })
  footer.appendChild(btn)
  listEl.appendChild(footer)
}

function renderLocalLibraryList(
  ctx: LocalLibraryViewContext,
  snapshot: LocalLibraryStateSnapshot = ctx.libController.getSnapshot()
): void {
  const listEl = $('lib-item-list')
  if (snapshot.loading && snapshot.items.length === 0) {
    ctx.libRenderedSeq = -1
    ctx.libRenderedIds = []
    listEl.innerHTML = ''
    listEl.scrollTop = 0
    renderLocalLibraryLoadingPlaceholder(listEl)
    return
  }
  if (snapshot.items.length === 0) {
    ctx.libRenderedSeq = -1
    ctx.libRenderedIds = []
    listEl.innerHTML = ''
    listEl.scrollTop = 0
    const emptyState = resolveLocalLibraryEmptyState(snapshot)
    const empty = document.createElement('div')
    empty.className = 'empty-state'
    empty.dataset.emptyKind = emptyState.kind

    const titleEl = document.createElement('div')
    titleEl.className = 'lib-empty-title'
    titleEl.textContent = emptyState.title
    const hintEl = document.createElement('div')
    hintEl.className = 'lib-empty-hint'
    hintEl.textContent = emptyState.hint
    empty.appendChild(titleEl)
    empty.appendChild(hintEl)

    if (emptyState.showReset) {
      const actionsEl = document.createElement('div')
      actionsEl.className = 'lib-empty-actions'
      const resetBtn = document.createElement('button')
      resetBtn.id = 'btn-lib-reset-filter'
      resetBtn.type = 'button'
      resetBtn.className = 'btn btn-secondary btn-sm lib-reset-filter-btn'
      resetBtn.textContent = '重置筛选'
      resetBtn.addEventListener('click', () => {
        resetLocalLibraryFilters(ctx)
      })
      actionsEl.appendChild(resetBtn)
      empty.appendChild(actionsEl)
    }

    listEl.appendChild(empty)
    return
  }

  const canAppend =
    ctx.libRenderedSeq === snapshot.requestSeq &&
    ctx.libRenderedIds.length > 0 &&
    snapshot.items.length >= ctx.libRenderedIds.length &&
    ctx.libRenderedIds.every((id, idx) => snapshot.items[idx]?.id === id)

  if (canAppend) {
    if (snapshot.items.length > ctx.libRenderedIds.length) {
      const existingFooter = listEl.querySelector<HTMLDivElement>('.lib-load-more-row')
      const frag = document.createDocumentFragment()
      for (let i = ctx.libRenderedIds.length; i < snapshot.items.length; i++) {
        const item = snapshot.items[i]
        frag.appendChild(createLocalLibraryRowElement(ctx, item))
        ctx.libRenderedIds.push(item.id)
      }
      if (existingFooter) {
        listEl.insertBefore(frag, existingFooter)
      } else {
        listEl.appendChild(frag)
      }
    }
    syncLocalLibraryLoadMoreFooter(ctx, listEl, snapshot)
    return
  }

  const preserveScroll = snapshot.trigger === 'db_changed'
  const prevScrollTop = preserveScroll ? listEl.scrollTop : 0
  listEl.innerHTML = ''
  const frag = document.createDocumentFragment()
  for (const item of snapshot.items) {
    frag.appendChild(createLocalLibraryRowElement(ctx, item))
  }
  listEl.appendChild(frag)
  ctx.libRenderedSeq = snapshot.requestSeq
  ctx.libRenderedIds = snapshot.items.map((item) => item.id)
  syncLocalLibraryLoadMoreFooter(ctx, listEl, snapshot)
  if (preserveScroll) {
    listEl.scrollTop = prevScrollTop
  } else if (
    snapshot.trigger === 'filter' ||
    snapshot.trigger === 'search' ||
    snapshot.trigger === 'reset' ||
    snapshot.trigger === 'manual'
  ) {
    listEl.scrollTop = 0
  }
}

function syncLocalLibraryAnnouncements(snapshot: LocalLibraryStateSnapshot): void {
  const statusAnnouncer = document.getElementById('lib-status-announcer')
  const errorAnnouncer = document.getElementById('lib-error-announcer')
  const announcement = formatLocalLibraryAnnouncement(snapshot)

  if (!announcement) {
    if (statusAnnouncer && statusAnnouncer.textContent !== '') {
      statusAnnouncer.textContent = ''
    }
    if (errorAnnouncer && errorAnnouncer.textContent !== '') {
      errorAnnouncer.textContent = ''
    }
    return
  }

  if (announcement.politeness === 'assertive') {
    if (statusAnnouncer && statusAnnouncer.textContent !== '') {
      statusAnnouncer.textContent = ''
    }
    if (errorAnnouncer) {
      if (snapshot.trigger === 'manual' || errorAnnouncer.textContent !== announcement.text) {
        errorAnnouncer.textContent = ''
        errorAnnouncer.textContent = announcement.text
      }
    }
    return
  }

  if (errorAnnouncer && errorAnnouncer.textContent !== '') {
    errorAnnouncer.textContent = ''
  }
  if (statusAnnouncer) {
    if (snapshot.trigger === 'manual' && statusAnnouncer.textContent === announcement.text) {
      statusAnnouncer.textContent = ''
      statusAnnouncer.textContent = announcement.text
    } else if (statusAnnouncer.textContent !== announcement.text) {
      statusAnnouncer.textContent = announcement.text
    }
  }
}

function applyLocalLibrarySnapshot(ctx: LocalLibraryViewContext, snapshot: LocalLibraryStateSnapshot): void {
  const listEl = $('lib-item-list')
  listEl.setAttribute('aria-busy', snapshot.loading ? 'true' : 'false')
  listEl.classList.toggle('is-loading', snapshot.loading && snapshot.items.length > 0)

  const refreshBtn = $<HTMLButtonElement>('btn-lib-refresh')
  refreshBtn.setAttribute('aria-disabled', snapshot.loading ? 'true' : 'false')
  refreshBtn.setAttribute('aria-busy', snapshot.loading ? 'true' : 'false')
  refreshBtn.classList.toggle('is-busy', snapshot.loading)
  refreshBtn.textContent = snapshot.loading ? '刷新中…' : '刷新'

  const countLabelEl = $('lib-count-label')
  const nextCountLabel = formatLocalLibraryCountLabel(snapshot)
  if (countLabelEl.textContent !== nextCountLabel) {
    countLabelEl.textContent = nextCountLabel
  }
  syncLocalLibraryAnnouncements(snapshot)

  const dbMetaEl = $('lib-db-meta')
  const nextDbMeta = formatLocalLibraryDbMeta(snapshot)
  if (nextDbMeta !== null && dbMetaEl.textContent !== nextDbMeta) {
    dbMetaEl.textContent = nextDbMeta
  }

  if (snapshot.technicalDetails) {
    setLibraryTechnicalDetails(snapshot.technicalDetails)
  }

  // Keep existing items visible during subsequent filter/search refreshes to avoid empty flashes and layout shift.
  if (snapshot.loading && snapshot.items.length > 0) {
    return
  }
  renderLocalLibraryList(ctx, snapshot)
}

async function refreshLocalLibrary(
  ctx: LocalLibraryViewContext,
  trigger: LocalLibraryRefreshTrigger = 'tab',
  silent?: boolean
): Promise<void> {
  if (ctx.deps.isDemoMode) return
  if (trigger === 'manual' || trigger === 'filter' || trigger === 'reset') {
    cancelPendingLibrarySearchTimer(ctx)
  }
  const query = $<HTMLInputElement>('lib-search-input').value.trim()
  const kind = $<HTMLSelectElement>('lib-kind-select').value || 'all'
  await ctx.libController.refresh({
    trigger,
    filter: { query, kind },
    silent
  })
}

async function handleLocalLibraryExport(
  ctx: LocalLibraryViewContext,
  item: NativeDbItemSummary,
  intent: 'inject' | 'workbench',
  btn: HTMLButtonElement,
  redactSecrets = false
): Promise<void> {
  const {
    store,
    getSettings,
    mergeIntoWorkbench,
    loadZipBytesIntoWorkbench,
    clearRecoveryActions,
    showRecoveryActions
  } = ctx.deps
  const settings = getSettings()
  btn.disabled = true
  setStatus(
    intent === 'inject'
      ? redactSecrets
        ? `正在对「${item.title}」出站脱敏并注入…`
        : `正在从本地库读取并注入「${item.title}」…`
      : `正在将「${item.title}」载入工作台…`
  )
  try {
    const res = await sendRuntimeMessage<BgNativeExportResponse>({
      type: 'bg:nativeExportItems',
      itemIds: [item.id],
      intent,
      restoreMode: settings.restoreMode,
      ...(redactSecrets ? { redactSecrets: true } : {})
    })
    if (!res?.ok) {
      const errMsg = res?.error || '未知错误'
      const blockedBySecretScan = Boolean(
        res?.blockedBySecretScan ||
          res?.injectResult?.blockedBySecretScan ||
          errMsg.includes('敏感密钥') ||
          errMsg.includes('一键脱敏')
      )
      if (blockedBySecretScan) {
        clearRecoveryActions()
      }
      if (intent === 'inject' && !redactSecrets && blockedBySecretScan) {
        btn.dataset.redactSecrets = '1'
        btn.textContent = '脱敏注入'
        btn.setAttribute('aria-label', formatLocalLibraryRowActionLabels(item.title, true).inject)
        btn.title = '点击出站脱敏后注入（不修改本地原件）'
        setStatus(`⚠️ ${errMsg} — 可再次点击「脱敏注入」直接脱敏发送，或点击「工作台」预览`)
        return
      }
      setStatus(`❌ 本地库操作失败：${errMsg}`)
      return
    }

    if (intent === 'inject') {
      const inj = res.injectResult
      if (inj?.ok) {
        clearRecoveryActions()
        setStatus(
          `✅ 已从本地库注入 ${inj.injectedCount ?? inj.attachmentCount ?? 1} 个附件 (${inj.summary || item.title})`
        )
      } else {
        try {
          const recoveryPayload = await reconstructNativeExportRecoveryPayload(
            res,
            item.title,
            settings,
            readWorkbenchZipFromBgResponse
          )
          if (recoveryPayload) {
            showRecoveryActions(recoveryPayload.attachments, recoveryPayload.summary, recoveryPayload.sourceLabel)
          } else {
            clearRecoveryActions()
          }
        } catch {
          clearRecoveryActions()
        }
        setStatus(`❌ 注入失败：${inj?.error || '当前标签页未接收附件'}`)
      }
      return
    }

    if (res.isPlainText) {
      const rawText = res.text || ''
      if (!rawText.trim()) {
        setStatus(`⚠️ 纯文本「${item.title}」内容为空，未加入工作台`)
        return
      }
      const preferredTitle = (res.archiveName || item.title || '').trim()
      const entry = createPlainTextWorkbenchItem({
        id: store.nextId('raw'),
        rawText,
        customName: preferredTitle,
        defaultExt: settings.defaultTextExt,
        smartFileName: settings.smartFileName
      })
      store.setLastArchiveSource(null)
      mergeIntoWorkbench([entry])
      activateTab('pack')
      setStatus(
        `✅ 已将纯文本「${item.title}」作为 ${entry.relativePath} 载入工作台（当前共 ${store.getItems().length} 个）`
      )
      return
    }

    const zipBytes = await readWorkbenchZipFromBgResponse(res)
    await loadZipBytesIntoWorkbench(zipBytes, res.archiveName || item.title)
    activateTab('pack')
  } catch (err) {
    setStatus(`❌ 本地库导出失败：${err instanceof Error ? err.message : String(err)}`)
  } finally {
    btn.disabled = false
  }
}

function scheduleDbChangedRefresh(ctx: LocalLibraryViewContext): void {
  if (ctx.libRefreshTimer !== null) clearTimeout(ctx.libRefreshTimer)
  ctx.libRefreshTimer = setTimeout(() => {
    ctx.libRefreshTimer = null
    const libPanelActive = $('panel-library').classList.contains('active')
    if (libPanelActive) {
      void refreshLocalLibrary(ctx, 'db_changed', true)
    }
  }, 300)
}

function bindLocalLibraryEvents(ctx: LocalLibraryViewContext): void {
  // Local SQLite Library Tab controls
  const libRefreshBtn = $<HTMLButtonElement>('btn-lib-refresh')
  libRefreshBtn.addEventListener('click', () => {
    if (libRefreshBtn.getAttribute('aria-disabled') === 'true' || ctx.libController.getSnapshot().loading) {
      return
    }
    void refreshLocalLibrary(ctx, 'manual', false)
  })
  $('lib-kind-select').addEventListener('change', () => void refreshLocalLibrary(ctx, 'filter', true))
  $('lib-search-input').addEventListener('input', () => {
    cancelPendingLibrarySearchTimer(ctx)
    ctx.libSearchTimer = setTimeout(() => {
      ctx.libSearchTimer = null
      void refreshLocalLibrary(ctx, 'search', true)
    }, 220)
  })
  const libListEl = $('lib-item-list')
  libListEl.addEventListener('scroll', () => {
    if (ctx.deps.isDemoMode) return
    const snap = ctx.libController.getSnapshot()
    if (!snap.connected || !snap.hasMore || snap.loading || snap.loadingMore || snap.loadMoreError) return
    if (libListEl.scrollTop + libListEl.clientHeight >= libListEl.scrollHeight - 80) {
      void ctx.libController.loadMore()
    }
  })
  $('btn-copy-ext-id').addEventListener('click', async () => {
    let extId = ctx.libExtensionId
    if (!extId && !ctx.deps.isDemoMode) {
      try {
        const res = await sendRuntimeMessage<{ ok: boolean; extensionId?: string }>({ type: 'bg:getExtensionId' })
        extId = res?.extensionId || ''
      } catch {}
    }
    if (!extId) {
      setStatus('❌ 未获取到当前浏览器扩展 ID')
      return
    }
    try {
      await navigator.clipboard.writeText(extId)
      setStatus(`✅ 已复制浏览器 ID (${extId})，请打开 ClipRelay 桌面端「设置 → 浏览器连接」粘贴并连接`)
    } catch {
      setStatus(`扩展 ID：${extId}`)
    }
  })
}

export function createLocalLibraryView(deps: LocalLibraryViewDeps): LocalLibraryView {
  const ctx: LocalLibraryViewContext = {
    deps,
    libController: null as unknown as LocalLibraryQueryController,
    libExtensionId: '',
    libRefreshTimer: null,
    libSearchTimer: null,
    libRenderedSeq: -1,
    libRenderedIds: []
  }

  ctx.libController = new LocalLibraryQueryController(
    {
      getStatus: () => sendRuntimeMessage<{ ok: boolean; status?: NativeBridgeStatus }>({ type: 'bg:nativeStatus' }),
      listItems: ({ kind, query, offset, limit, includeStats }) =>
        sendRuntimeMessage<BgNativeListResponse>({
          type: 'bg:nativeListItems',
          kind,
          query,
          offset,
          limit,
          includeStats
        })
    },
    {
      onStateChange: (snapshot) => applyLocalLibrarySnapshot(ctx, snapshot),
      onStatusUpdate: (status) => updateLibraryBridgeUi(ctx, status),
      onUserMessage: (message) => setStatus(message)
    }
  )

  return {
    refresh: (trigger = 'tab', silent) => refreshLocalLibrary(ctx, trigger, silent),
    applyExternalStatus: (status) => ctx.libController.applyExternalStatus(status),
    scheduleDbChangedRefresh: () => scheduleDbChangedRefresh(ctx),
    bindEvents: () => bindLocalLibraryEvents(ctx)
  }
}
