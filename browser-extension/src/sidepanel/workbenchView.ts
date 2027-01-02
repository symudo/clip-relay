import { formatBytes } from '../../../protocol/ts/fileNaming'
import { formatTokens } from '../../../protocol/ts/tokenEstimator'
import type { ExtensionSettings } from '../shared/settings'
import { WORKBENCH_CLEAR_UNDO_MS, WorkbenchClearUndoState } from '../shared/workbenchUndo'
import { $, needsFocusHandoff, setStatus } from './dom'
import { focusFirstVisible, restoreFocusIfContained } from './focusHandoff'
import type { WorkbenchItem, WorkbenchStore } from './workbenchStore'

export interface WorkbenchViewDeps {
  store: WorkbenchStore
  getSettings: () => ExtensionSettings
  getMaxAttachmentBytes: () => number
}

export interface WorkbenchView {
  syncSummary: () => void
  renderFileList: () => void
  mergeIntoWorkbench: (incoming: WorkbenchItem[]) => number
  clearWorkbenchList: () => void
  undoClearWorkbenchList: () => void
  hideClearUndoBar: () => void
  showClearUndoBar: (clearedCount: number) => void
  syncClearUndoPauseState: () => void
  bindEvents: () => void
}

interface WorkbenchViewContext {
  deps: WorkbenchViewDeps
  clearUndoState: WorkbenchClearUndoState<WorkbenchItem>
  undoBarPointerHovered: boolean
  undoBarFocusWithin: boolean
}

export function createLucideTile(item: WorkbenchItem): HTMLSpanElement {
  const tile = document.createElement('span')
  let tint = 'tint-blue'
  let paths =
    '<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/>'
  if (item.isSensitive) {
    tint = 'tint-red'
    paths = '<rect width="18" height="11" x="3" y="11" rx="2" ry="2"/><path d="M7 11V7a5 5 0 0 1 10 0v4"/>'
  } else if (item.mimeType.startsWith('image/')) {
    tint = 'tint-teal'
    paths =
      '<rect width="18" height="18" x="3" y="3" rx="2" ry="2"/><circle cx="9" cy="9" r="2"/><path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21"/>'
  } else if (item.mimeType === 'application/pdf') {
    tint = 'tint-amber'
    paths =
      '<path d="M15 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V7Z"/><path d="M14 2v4a2 2 0 0 0 2 2h4"/><path d="M10 13H8"/><path d="M16 17H8"/>'
  } else if (item.isBinary) {
    tint = 'tint-indigo'
    paths =
      '<path d="M21 8a2 2 0 0 0-1-1.73l-7-4a2 2 0 0 0-2 0l-7 4A2 2 0 0 0 3 8v8a2 2 0 0 0 1 1.73l7 4a2 2 0 0 0 2 0l7-4A2 2 0 0 0 21 16Z"/><path d="m3.3 7 8.7 5 8.7-5"/><path d="M12 22V12"/>'
  }
  tile.className = `tile ${tint}`
  tile.setAttribute('aria-hidden', 'true')
  tile.innerHTML = `<svg class="ic" viewBox="0 0 24 24">${paths}</svg>`
  return tile
}

function getClearUndoFocusFallbackCandidates(): (HTMLElement | null)[] {
  return [
    document.getElementById('btn-clear-workbench'),
    document.getElementById('btn-select-all'),
    document.querySelector<HTMLElement>('.tabs .tab.active')
  ]
}

function formatClearUndoMessage(clearedCount: number): string {
  const undoSeconds = Math.max(1, Math.round(WORKBENCH_CLEAR_UNDO_MS / 1000))
  return `已清空 ${clearedCount} 个文件（${undoSeconds} 秒内可撤销，悬停/聚焦暂停）`
}

function syncClearUndoPauseState(ctx: WorkbenchViewContext): void {
  if (!ctx.clearUndoState.get()) return
  if (ctx.undoBarPointerHovered || ctx.undoBarFocusWithin) {
    ctx.clearUndoState.pause()
  } else {
    ctx.clearUndoState.resume()
  }
}

function hideClearUndoBar(ctx: WorkbenchViewContext): void {
  ctx.undoBarPointerHovered = false
  ctx.undoBarFocusWithin = false
  ctx.clearUndoState.discard()
  const bar = document.getElementById('status-undo-bar')
  restoreFocusIfContained(bar, getClearUndoFocusFallbackCandidates())
  bar?.classList.add('hidden')
}

function showClearUndoBar(ctx: WorkbenchViewContext, clearedCount: number): void {
  const bar = document.getElementById('status-undo-bar')
  bar?.classList.remove('hidden')
  const label = document.getElementById('status-undo-label')
  if (label) {
    const message = formatClearUndoMessage(clearedCount)
    label.textContent = ''
    label.textContent = message
  }
  ctx.undoBarPointerHovered = bar ? bar.matches(':hover') : false
  ctx.undoBarFocusWithin =
    bar !== null && document.activeElement instanceof Node && bar.contains(document.activeElement)
  syncClearUndoPauseState(ctx)
}

function syncWorkbenchSummary(ctx: WorkbenchViewContext): void {
  const { store, getSettings, getMaxAttachmentBytes } = ctx.deps
  const items = store.getItems()
  const settings = getSettings()
  const checked = store.getChosenItems()
  const totalBytes = checked.reduce((sum, i) => sum + i.bytes.byteLength, 0)
  const totalTokens = checked.reduce((sum, i) => sum + i.estimatedTokens, 0)
  const hasAnyTokens = totalTokens > 0 || items.some((i) => i.estimatedTokens > 0)
  const mediaCount = checked.filter((i) => i.isMedia).length

  $('pack-count-label').textContent =
    `已选 ${checked.length} / ${items.length} 文件${mediaCount > 0 ? ` · 含 ${mediaCount} 媒体` : ''} · ${formatBytes(totalBytes)}${hasAnyTokens ? ` · ${formatTokens(totalTokens)}` : ''}`

  const clearBtn = document.getElementById('btn-clear-workbench') as HTMLButtonElement | null
  if (clearBtn) {
    clearBtn.disabled = items.length === 0
  }

  const sensitiveChecked = checked.filter((it) => it.isSensitive)
  const itemsWithSecrets = items.filter((it) => (it.secretMatchCount ?? 0) > 0)
  const redactedItems = items.filter((it) => it.originalBeforeRedaction !== undefined)
  const banner = $('sensitive-banner')
  const redactBtn = document.getElementById('btn-redact-sensitive')
  const undoRedactBtn = document.getElementById('btn-undo-redact-sensitive')
  const excludeBtn = document.getElementById('btn-exclude-sensitive')
  if (sensitiveChecked.length > 0 || itemsWithSecrets.length > 0 || redactedItems.length > 0) {
    banner.classList.remove('hidden')
    const ruleSet = new Set<string>()
    let totalSecretMatches = 0
    for (const it of itemsWithSecrets) {
      totalSecretMatches += it.secretMatchCount ?? 0
      for (const r of it.secretRules ?? []) ruleSet.add(r)
    }
    const rulesSummary = Array.from(ruleSet).slice(0, 3).join(', ')
    if (sensitiveChecked.length > 0 && totalSecretMatches > 0) {
      $('sensitive-text').textContent =
        `包含 ${sensitiveChecked.length} 个敏感文件（检测到 ${totalSecretMatches} 处密钥：${rulesSummary}）`
    } else if (sensitiveChecked.length > 0) {
      $('sensitive-text').textContent = `包含 ${sensitiveChecked.length} 个敏感文件（如 .env / 密钥）`
    } else if (totalSecretMatches > 0) {
      $('sensitive-text').textContent =
        `已拦截 ${itemsWithSecrets.length} 个含密钥文件（${totalSecretMatches} 处：${rulesSummary}），可一键脱敏后发送`
    } else {
      $('sensitive-text').textContent = `已对 ${redactedItems.length} 个含密钥文件开启出站脱敏（可随时撤销）`
    }
    redactBtn?.classList.toggle('hidden', totalSecretMatches === 0)
    undoRedactBtn?.classList.toggle('hidden', redactedItems.length === 0)
    excludeBtn?.classList.toggle('hidden', sensitiveChecked.length === 0)
  } else {
    restoreFocusIfContained(banner, [document.getElementById('btn-select-all')])
    banner.classList.add('hidden')
  }

  const limitHint = document.getElementById('size-limit-hint')
  if (limitHint) {
    const maxBytes = getMaxAttachmentBytes()
    if (maxBytes <= 0 || checked.length === 0) {
      limitHint.classList.add('hidden')
      limitHint.classList.remove('is-warn')
    } else {
      const oversizedUnsplittable = checked.filter(
        (it) => (it.isBinary || it.isMedia) && it.bytes.byteLength > maxBytes
      )
      if (oversizedUnsplittable.length > 0) {
        const names = oversizedUnsplittable
          .slice(0, 2)
          .map((it) => it.relativePath)
          .join('、')
        limitHint.textContent = `单文件超限（>${settings.maxAttachmentSizeMb} MB 且不可无损拆分）：${names}${oversizedUnsplittable.length > 2 ? ` 等 ${oversizedUnsplittable.length} 个` : ''}，请取消勾选或调大上限`
        limitHint.classList.add('is-warn')
        limitHint.classList.remove('hidden')
      } else if (totalBytes > maxBytes) {
        limitHint.textContent = `当前总计 ${formatBytes(totalBytes)}，超过单附件 ${settings.maxAttachmentSizeMb} MB 上限；注入或导出时将自动拆分为多个独立可读附件`
        limitHint.classList.remove('is-warn')
        limitHint.classList.remove('hidden')
      } else {
        limitHint.classList.add('hidden')
        limitHint.classList.remove('is-warn')
      }
    }
  }
}

function renderFileList(ctx: WorkbenchViewContext): void {
  const { store } = ctx.deps
  const items = store.getItems()
  const container = $('file-list')
  container.replaceChildren()
  syncWorkbenchSummary(ctx)

  if (items.length === 0) {
    const empty = document.createElement('div')
    empty.className = 'empty-state'
    empty.textContent =
      '工作台为空。点上方「读剪贴板一键注入」或「读入列表」，即可无损还原 ClipRelay 归档（含完整目录树、代码、图片与 PDF）。'
    container.appendChild(empty)
    return
  }

  for (const item of items) {
    const row = document.createElement('div')
    row.className = `file-row${item.isSensitive ? ' sensitive' : ''}`

    const mainLabel = document.createElement('label')
    mainLabel.className = 'file-row-main'

    const cb = document.createElement('input')
    cb.type = 'checkbox'
    cb.className = 'file-checkbox'
    cb.checked = store.isChecked(item.id)
    cb.addEventListener('change', () => {
      store.setChecked(item.id, cb.checked)
      syncWorkbenchSummary(ctx)
    })

    const tile = createLucideTile(item)

    const meta = document.createElement('div')
    meta.className = 'file-meta'

    const pathEl = document.createElement('div')
    pathEl.className = 'file-path'
    pathEl.textContent = item.relativePath

    const sub = document.createElement('div')
    sub.className = 'file-sub'
    const addTag = (text: string, cls = '') => {
      const span = document.createElement('span')
      span.className = `tag ${cls}`.trim()
      span.textContent = text
      sub.appendChild(span)
    }

    addTag(item.isBinary ? item.mimeType : item.language)
    if (item.snippetCount > 1) addTag(`${item.snippetCount} 切片`)
    addTag(formatBytes(item.bytes.byteLength))
    if (item.estimatedTokens > 0) addTag(formatTokens(item.estimatedTokens))
    if (item.secretMatchCount && item.secretMatchCount > 0) {
      const ruleTag = (item.secretRules ?? []).slice(0, 2).join(', ')
      addTag(`密钥 ${item.secretMatchCount} (${ruleTag})`, 'sensitive-tag')
    } else if (item.isSensitive) {
      addTag('敏感', 'sensitive-tag')
    }

    meta.append(pathEl, sub)
    mainLabel.append(cb, tile, meta)

    const rmBtn = document.createElement('button')
    rmBtn.type = 'button'
    rmBtn.className = 'row-remove-btn'
    rmBtn.title = '从列表移除'
    rmBtn.setAttribute('aria-label', `移除 ${item.relativePath}`)
    rmBtn.innerHTML =
      '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>'
    rmBtn.addEventListener('click', (ev) => {
      ev.stopPropagation()
      const shouldRestoreFocus = document.activeElement === rmBtn
      const removedIndex = store.removeItem(item.id)
      renderFileList(ctx)
      if (shouldRestoreFocus) {
        const remainingBtns = Array.from(container.querySelectorAll<HTMLButtonElement>('.row-remove-btn'))
        const targetIndex =
          remainingBtns.length > 0 ? Math.min(Math.max(removedIndex, 0), remainingBtns.length - 1) : -1
        focusFirstVisible([
          targetIndex >= 0 ? remainingBtns[targetIndex] : null,
          document.getElementById('btn-select-all')
        ])
      }
    })
    row.append(mainLabel, rmBtn)

    container.appendChild(row)
  }
}

function clearWorkbenchList(ctx: WorkbenchViewContext): void {
  const { store } = ctx.deps
  const items = store.getItems()
  if (items.length === 0) return
  const clearBtn = document.getElementById('btn-clear-workbench')
  const fileListEl = document.getElementById('file-list')
  const activeEl = document.activeElement
  const shouldMoveFocusToUndo = activeEl !== null && (activeEl === clearBtn || Boolean(fileListEl?.contains(activeEl)))
  const snapshot = ctx.clearUndoState.capture(
    items,
    store.getUncheckedIds(),
    store.getLastArchiveSource(),
    () => {
      hideClearUndoBar(ctx)
    },
    WORKBENCH_CLEAR_UNDO_MS
  )
  store.clear()
  renderFileList(ctx)
  showClearUndoBar(ctx, snapshot.clearedCount)
  setStatus(formatClearUndoMessage(snapshot.clearedCount))
  if (shouldMoveFocusToUndo) {
    focusFirstVisible([
      document.getElementById('btn-undo-clear'),
      document.getElementById('btn-select-all'),
      document.querySelector<HTMLElement>('.tabs .tab.active')
    ])
  }
}

function undoClearWorkbenchList(ctx: WorkbenchViewContext): void {
  ctx.undoBarPointerHovered = false
  ctx.undoBarFocusWithin = false
  const bar = document.getElementById('status-undo-bar')
  const shouldRestoreFocus =
    bar !== null &&
    document.activeElement !== null &&
    (bar === document.activeElement || bar.contains(document.activeElement))
  const snapshot = ctx.clearUndoState.take()
  bar?.classList.add('hidden')
  if (!snapshot) {
    if (shouldRestoreFocus) {
      focusFirstVisible(getClearUndoFocusFallbackCandidates())
    }
    return
  }
  ctx.deps.store.restoreSnapshot(snapshot)
  renderFileList(ctx)
  setStatus(`已恢复 ${snapshot.items.length} 个文件`)
  if (shouldRestoreFocus) {
    focusFirstVisible(getClearUndoFocusFallbackCandidates())
  }
}

function bindWorkbenchEvents(ctx: WorkbenchViewContext): void {
  const { store } = ctx.deps

  $('btn-clear-workbench').addEventListener('click', () => {
    clearWorkbenchList(ctx)
  })

  const undoBar = $('status-undo-bar')
  undoBar.addEventListener('mouseenter', () => {
    ctx.undoBarPointerHovered = true
    syncClearUndoPauseState(ctx)
  })
  undoBar.addEventListener('mouseleave', () => {
    ctx.undoBarPointerHovered = false
    syncClearUndoPauseState(ctx)
  })
  undoBar.addEventListener('focusin', () => {
    ctx.undoBarFocusWithin = true
    syncClearUndoPauseState(ctx)
  })
  undoBar.addEventListener('focusout', (ev) => {
    const next = ev.relatedTarget
    ctx.undoBarFocusWithin = next instanceof Node && undoBar.contains(next)
    syncClearUndoPauseState(ctx)
  })

  $('btn-undo-clear').addEventListener('click', () => {
    undoClearWorkbenchList(ctx)
  })

  $('btn-undo-dismiss').addEventListener('click', () => {
    hideClearUndoBar(ctx)
  })

  $('btn-select-all').addEventListener('click', () => {
    store.selectAll()
    renderFileList(ctx)
  })
  $('btn-select-none').addEventListener('click', () => {
    store.invertSelection()
    renderFileList(ctx)
  })

  const redactSensitiveBtn = $('btn-redact-sensitive')
  redactSensitiveBtn.addEventListener('click', () => {
    const shouldRestoreFocus = document.activeElement === redactSensitiveBtn
    const { totalRedacted, redactedFiles } = store.redactSecrets()
    if (totalRedacted > 0) {
      renderFileList(ctx)
      setStatus(`✅ 已一键脱敏 ${redactedFiles} 个文件中的 ${totalRedacted} 处密钥（仅修改发送副本，可随时撤销）`)
      if (shouldRestoreFocus && needsFocusHandoff(redactSensitiveBtn)) {
        focusFirstVisible([
          document.getElementById('btn-undo-redact-sensitive'),
          document.getElementById('btn-exclude-sensitive'),
          document.getElementById('btn-select-all')
        ])
      }
    }
  })

  const undoRedactSensitiveBtn = $('btn-undo-redact-sensitive')
  undoRedactSensitiveBtn.addEventListener('click', () => {
    const shouldRestoreFocus = document.activeElement === undoRedactSensitiveBtn
    const { restoredFiles } = store.undoRedactSecrets()
    if (restoredFiles > 0) {
      renderFileList(ctx)
      setStatus(`已撤销 ${restoredFiles} 个文件的出站脱敏，恢复原始内容`)
      if (shouldRestoreFocus && needsFocusHandoff(undoRedactSensitiveBtn)) {
        focusFirstVisible([
          document.getElementById('btn-redact-sensitive'),
          document.getElementById('btn-exclude-sensitive'),
          document.getElementById('btn-select-all')
        ])
      }
    }
  })

  const excludeSensitiveBtn = $('btn-exclude-sensitive')
  excludeSensitiveBtn.addEventListener('click', () => {
    const shouldRestoreFocus = document.activeElement === excludeSensitiveBtn
    store.excludeSensitive()
    renderFileList(ctx)
    if (shouldRestoreFocus && needsFocusHandoff(excludeSensitiveBtn)) {
      focusFirstVisible([
        document.getElementById('btn-redact-sensitive'),
        document.getElementById('btn-undo-redact-sensitive'),
        document.getElementById('btn-select-all')
      ])
    }
  })
}

export function createWorkbenchView(deps: WorkbenchViewDeps): WorkbenchView {
  const ctx: WorkbenchViewContext = {
    deps,
    clearUndoState: new WorkbenchClearUndoState<WorkbenchItem>(),
    undoBarPointerHovered: false,
    undoBarFocusWithin: false
  }

  function mergeIntoWorkbench(incoming: WorkbenchItem[]): number {
    const { added, touched } = deps.store.mergeIntoWorkbench(incoming, {
      excludeSensitiveByDefault: deps.getSettings().excludeSensitiveByDefault
    })
    if (touched > 0) {
      hideClearUndoBar(ctx)
    }
    renderFileList(ctx)
    return added
  }

  return {
    syncSummary: () => syncWorkbenchSummary(ctx),
    renderFileList: () => renderFileList(ctx),
    mergeIntoWorkbench,
    clearWorkbenchList: () => clearWorkbenchList(ctx),
    undoClearWorkbenchList: () => undoClearWorkbenchList(ctx),
    hideClearUndoBar: () => hideClearUndoBar(ctx),
    showClearUndoBar: (clearedCount: number) => showClearUndoBar(ctx, clearedCount),
    syncClearUndoPauseState: () => syncClearUndoPauseState(ctx),
    bindEvents: () => bindWorkbenchEvents(ctx)
  }
}
