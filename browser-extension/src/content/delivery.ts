import type { UploadMode } from '../shared/settings'
import type { DeliveryChannel, SiteAdapter } from './adapters/types'

export const OVERLAY_HOST_ID = 'blockclip-ext-overlay-host'

export interface DeliverFileOptions {
  adapter: SiteAdapter
  file: File
  uploadMode: UploadMode
  preferredChannel?: DeliveryChannel
  excludeChannels?: DeliveryChannel[]
  verifyTimeoutMs?: number
  doc?: Document
}

export interface DeliverFilesOptions {
  adapter: SiteAdapter
  files: File[]
  uploadMode: UploadMode
  preferredChannel?: DeliveryChannel
  verifyTimeoutMs?: number
  doc?: Document
}

export type DeliveryConfirmation = 'confirmed' | 'unverified' | 'failed'

export interface DeliverFileResult {
  ok: boolean
  confirmation?: DeliveryConfirmation
  strategy?: DeliveryChannel
  injectedCount?: number
  failedCount?: number
  error?: string
}

let syntheticDispatchDepth = 0

export function isDispatchingSyntheticEvent(): boolean {
  return syntheticDispatchDepth > 0
}

function escapeCssAttr(str: string): string {
  return str.replace(/\\/g, '\\\\').replace(/"/g, '\\"')
}

const TEXT_LIKE_EXTS = new Set([
  '.txt',
  '.md',
  '.markdown',
  '.json',
  '.csv',
  '.tsv',
  '.xml',
  '.yaml',
  '.yml',
  '.toml',
  '.ini',
  '.log',
  '.html',
  '.htm',
  '.css',
  '.js',
  '.ts',
  '.tsx',
  '.jsx',
  '.py',
  '.rs',
  '.go',
  '.java',
  '.kt',
  '.sql',
  '.sh'
])

function buildFileAcceptMatch(input: HTMLInputElement, file: File): boolean {
  if (input.disabled || input.webkitdirectory || input.hasAttribute('webkitdirectory')) return false
  const accept = (input.accept || '').toLowerCase().trim()
  if (!accept) return true
  const parts = accept
    .split(',')
    .map((s) => s.trim())
    .filter(Boolean)
  if (parts.length === 0) return true

  const dotIdx = file.name.lastIndexOf('.')
  const ext = dotIdx >= 0 ? file.name.slice(dotIdx).toLowerCase() : ''
  const mime = (file.type || '').toLowerCase()
  const isTextLike = mime.startsWith('text/') || TEXT_LIKE_EXTS.has(ext)

  for (const p of parts) {
    if (p === '*' || p === '*/*') return true
    if (ext && p === ext) return true
    if (mime && p === mime) return true
    if (mime && p.endsWith('/*') && mime.startsWith(p.slice(0, -1))) return true
    if (ext === '.zip' && (p.includes('zip') || p.includes('compressed') || p === 'application/*')) return true
    if (isTextLike && p.startsWith('text/')) return true
  }

  return false
}

export function pickBestFileInput(
  scope: HTMLElement | null,
  file: File,
  doc: Document = document
): HTMLInputElement | null {
  const roots: ParentNode[] = scope && scope !== doc.body ? [scope, doc] : [doc]
  const seen = new Set<HTMLInputElement>()
  const candidates: HTMLInputElement[] = []

  for (const root of roots) {
    for (const el of Array.from(root.querySelectorAll('input[type="file"]'))) {
      const inp = el as HTMLInputElement
      if (!seen.has(inp)) {
        seen.add(inp)
        candidates.push(inp)
      }
    }
  }

  let best: HTMLInputElement | null = null
  let bestScore = -Infinity

  for (const input of candidates) {
    if (!buildFileAcceptMatch(input, file)) continue
    let score = 0
    const accept = (input.accept || '').toLowerCase()
    if (scope?.contains(input)) score += 6
    if (input.multiple) score += 2
    if (!accept) score += 2
    if (accept === '*' || accept.includes('*/*')) score += 2
    const lowerName = file.name.toLowerCase()
    if (lowerName.endsWith('.zip') && accept.includes('zip')) score += 4
    if (file.type.startsWith('image/') && accept.includes('image')) score += 4
    if (!lowerName.endsWith('.zip') && (accept.includes('text') || accept.includes('.md') || accept.includes('.txt'))) {
      score += 3
    }
    if (input.closest('[role="dialog"]')) score -= 5
    if (score > bestScore) {
      bestScore = score
      best = input
    }
  }

  return bestScore >= 1 ? best : null
}

function createDataTransferWithFiles(files: File[]): DataTransfer {
  const dt = new DataTransfer()
  for (const f of files) dt.items.add(f)
  return dt
}

function createDataTransferWithFile(file: File): DataTransfer {
  return createDataTransferWithFiles([file])
}

function releaseDataTransfer(dt: DataTransfer | null): void {
  if (!dt) return
  try {
    dt.items?.clear?.()
  } catch {}
  try {
    dt.clearData?.()
  } catch {}
}

function dispatchPasteChannel(target: HTMLElement, file: File): { ok: boolean; release: () => void } {
  let dt: DataTransfer | null = null
  try {
    target.focus?.()
    dt = createDataTransferWithFile(file)
    const evt = new ClipboardEvent('paste', {
      bubbles: true,
      cancelable: true,
      composed: true,
      clipboardData: dt
    })
    if (!evt.clipboardData) {
      try {
        Object.defineProperty(evt, 'clipboardData', { value: dt, configurable: true })
      } catch {}
    } else if (evt.clipboardData.files.length === 0 && evt.clipboardData.items) {
      try {
        evt.clipboardData.items.add(file)
      } catch {}
    }
    syntheticDispatchDepth++
    try {
      target.dispatchEvent(evt)
    } finally {
      syntheticDispatchDepth--
    }
    const captured = dt
    return { ok: true, release: () => releaseDataTransfer(captured) }
  } catch {
    releaseDataTransfer(dt)
    return { ok: false, release: () => {} }
  }
}

function dispatchDropChannel(target: HTMLElement, file: File): { ok: boolean; release: () => void } {
  let dt: DataTransfer | null = null
  try {
    dt = createDataTransferWithFile(file)
    const fire = (type: string, dataTransfer: DataTransfer): boolean => {
      const evt = new DragEvent(type, {
        bubbles: true,
        cancelable: type !== 'dragleave' && type !== 'dragend',
        composed: true,
        dataTransfer
      })
      if (!evt.dataTransfer) {
        try {
          Object.defineProperty(evt, 'dataTransfer', { value: dataTransfer, configurable: true })
        } catch {}
      }
      return target.dispatchEvent(evt) || true
    }

    fire('dragenter', dt)
    fire('dragover', dt)
    fire('drop', dt)
    const emptyDt = new DataTransfer()
    fire('dragleave', emptyDt)
    fire('dragend', emptyDt)

    const captured = dt
    return { ok: true, release: () => releaseDataTransfer(captured) }
  } catch {
    releaseDataTransfer(dt)
    return { ok: false, release: () => {} }
  }
}

function dispatchInputChannelMany(
  scope: HTMLElement | null,
  files: File[],
  doc: Document
): { ok: boolean; release: () => void } {
  if (files.length === 0) return { ok: false, release: () => {} }
  const input = pickBestFileInput(scope, files[0], doc)
  if (!input) return { ok: false, release: () => {} }
  if (files.length > 1 && (!input.multiple || !files.every((f) => buildFileAcceptMatch(input, f)))) {
    return { ok: false, release: () => {} }
  }
  let dt: DataTransfer | null = null
  try {
    dt = createDataTransferWithFiles(files)
    const filesSetter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'files')?.set
    if (filesSetter) {
      filesSetter.call(input, dt.files)
    } else {
      ;(input as any).files = dt.files
    }
    input.dispatchEvent(new Event('input', { bubbles: true, composed: true }))
    input.dispatchEvent(new Event('change', { bubbles: true, composed: true }))
    const captured = dt
    return {
      ok: true,
      release: () => releaseDataTransfer(captured)
    }
  } catch {
    releaseDataTransfer(dt)
    return { ok: false, release: () => {} }
  }
}

function dispatchInputChannel(
  scope: HTMLElement | null,
  file: File,
  doc: Document
): { ok: boolean; release: () => void } {
  return dispatchInputChannelMany(scope, [file], doc)
}

function isExcludedNode(node: Element, editor: HTMLElement | null, allowInsideEditor = false): boolean {
  if (node.closest?.(`#${OVERLAY_HOST_ID}`)) return true
  if (editor) {
    if (node === editor) return true
    if (!allowInsideEditor && editor.contains(node)) return true
  }
  return false
}

function countSignals(
  scope: HTMLElement,
  selectors: string[],
  editor: HTMLElement | null,
  allowInsideEditor = false
): number {
  if (selectors.length === 0) return 0
  let count = 0
  const combined = selectors.join(', ')
  try {
    for (const el of Array.from(scope.querySelectorAll(combined))) {
      if (!isExcludedNode(el, editor, allowInsideEditor)) count++
    }
  } catch {}
  return count
}

function countFileNameMentions(
  scope: HTMLElement,
  fileName: string,
  editor: HTMLElement | null,
  allowInsideEditor = false
): number {
  const needle = fileName.toLowerCase()
  const stem = needle.replace(/\.[^.]+$/, '')
  let hits = 0

  try {
    const attrQuery = stem.length >= 4 ? stem : needle
    if (attrQuery.length >= 3) {
      const attrSel = `[title*="${escapeCssAttr(attrQuery)}" i], [aria-label*="${escapeCssAttr(attrQuery)}" i]`
      for (const el of Array.from(scope.querySelectorAll(attrSel))) {
        if (!isExcludedNode(el, editor, allowInsideEditor)) hits++
      }
    }
  } catch {}

  const walker = scope.ownerDocument.createTreeWalker(scope, NodeFilter.SHOW_TEXT)
  let current = walker.nextNode()
  while (current) {
    const parentEl = current.parentElement
    if (parentEl && !isExcludedNode(parentEl, editor, allowInsideEditor)) {
      const txt = (current.nodeValue || '').toLowerCase()
      if (txt.includes(needle) || (stem.length >= 6 && txt.includes(stem))) {
        hits++
      }
    }
    current = walker.nextNode()
  }
  return hits
}

function waitForAttachmentConfirmation(
  scope: HTMLElement,
  adapter: SiteAdapter,
  fileName: string,
  editor: HTMLElement | null,
  timeoutMs: number
): { promise: Promise<boolean>; cancel: () => void } {
  const allowInside = Boolean(adapter.allowAttachmentSignalsInsideEditor)
  const baselinePreviews = countSignals(scope, adapter.attachmentPreviewSelectors, editor, allowInside)
  const baselineProgress = countSignals(scope, adapter.progressSelectors, editor, allowInside)
  const baselineNames = countFileNameMentions(scope, fileName, editor, allowInside)

  const check = (): boolean => {
    if (countFileNameMentions(scope, fileName, editor, allowInside) > baselineNames) return true
    if (countSignals(scope, adapter.attachmentPreviewSelectors, editor, allowInside) > baselinePreviews) return true
    if (countSignals(scope, adapter.progressSelectors, editor, allowInside) > baselineProgress) return true
    return false
  }

  let cleanup: () => void = () => {}
  const promise = new Promise<boolean>((resolve) => {
    if (check()) {
      resolve(true)
      return
    }
    let done = false
    let timer: ReturnType<typeof setTimeout> | null = null
    const finish = (result: boolean) => {
      if (done) return
      done = true
      observer.disconnect()
      if (timer !== null) {
        clearTimeout(timer)
        timer = null
      }
      resolve(result)
    }
    const observer = new MutationObserver(() => {
      if (check()) finish(true)
    })
    cleanup = () => finish(false)
    try {
      observer.observe(scope, { childList: true, subtree: true, attributes: true, characterData: true })
    } catch {
      finish(false)
      return
    }
    timer = setTimeout(() => {
      finish(check())
    }, timeoutMs)
  })

  return { promise, cancel: cleanup }
}

export function buildChannelOrder(
  uploadMode: UploadMode,
  adapterOrder: DeliveryChannel[],
  preferredChannel?: DeliveryChannel
): DeliveryChannel[] {
  if (uploadMode !== 'auto') return [uploadMode]
  const ordered: DeliveryChannel[] = []
  if (preferredChannel && adapterOrder.includes(preferredChannel)) {
    ordered.push(preferredChannel)
  }
  for (const ch of adapterOrder) {
    if (!ordered.includes(ch)) ordered.push(ch)
  }
  return ordered
}

function computeDynamicTimeoutMs(sizeBytes: number, explicit?: number): number {
  if (typeof explicit === 'number') return explicit
  return Math.min(5000, 1200 + Math.floor(sizeBytes / (1024 * 1024)) * 120)
}

export async function deliverFileToPage(options: DeliverFileOptions): Promise<DeliverFileResult> {
  const doc = options.doc ?? document
  const { adapter, file, uploadMode, preferredChannel } = options
  const editor = adapter.findEditor(doc)
  const scope = adapter.findUploadScope(editor, doc)
  const dropTarget = adapter.findDropTarget(editor, doc)

  if (!editor && !pickBestFileInput(scope, file, doc)) {
    return {
      ok: false,
      confirmation: 'failed',
      error: `未找到 ${adapter.displayName} 输入框或文件上传入口`
    }
  }

  const rawChannels = buildChannelOrder(uploadMode, adapter.defaultOrder, preferredChannel)
  const excluded = options.excludeChannels?.length ? new Set(options.excludeChannels) : null
  const channels = excluded ? rawChannels.filter((ch) => !excluded.has(ch)) : rawChannels
  if (channels.length === 0) {
    return {
      ok: false,
      confirmation: 'failed',
      error: `未检测到 ${adapter.displayName} 附件挂载，请在侧边栏切换投递模式后重试`
    }
  }
  const primaryTimeout = computeDynamicTimeoutMs(file.size, options.verifyTimeoutMs)
  const fallbackTimeout = Math.min(primaryTimeout, Math.max(700, Math.floor(primaryTimeout * 0.6)))

  for (let i = 0; i < channels.length; i++) {
    const channel = channels[i]
    const watchMs = i === 0 ? primaryTimeout : fallbackTimeout
    const watcher = waitForAttachmentConfirmation(scope, adapter, file.name, editor, watchMs)

    let attempt: { ok: boolean; release: () => void }
    if (channel === 'paste') {
      attempt = editor ? dispatchPasteChannel(editor, file) : { ok: false, release: () => {} }
    } else if (channel === 'drop') {
      attempt = dropTarget ? dispatchDropChannel(dropTarget, file) : { ok: false, release: () => {} }
    } else {
      attempt = dispatchInputChannel(scope, file, doc)
    }

    if (!attempt.ok) {
      watcher.cancel()
      continue
    }
    setTimeout(() => attempt.release(), 5000)

    const confirmed = await watcher.promise
    if (confirmed) {
      return { ok: true, confirmation: 'confirmed', strategy: channel, injectedCount: 1 }
    }

    if (uploadMode !== 'auto') {
      return {
        ok: false,
        confirmation: 'unverified',
        strategy: channel,
        injectedCount: 0,
        error: `已通过 ${channel} 派发到 ${adapter.displayName}，但未检测到页面附件确认；请检查页面是否已挂载或在侧边栏切换投递模式重试`
      }
    }
  }

  return {
    ok: false,
    confirmation: 'failed',
    error: `未检测到 ${adapter.displayName} 附件挂载，请在侧边栏切换投递模式后重试`
  }
}

export async function deliverFilesToPage(options: DeliverFilesOptions): Promise<DeliverFileResult> {
  const { files } = options
  if (files.length === 0) return { ok: false, confirmation: 'failed', error: '没有可注入的文件' }
  if (files.length === 1) {
    return deliverFileToPage({
      adapter: options.adapter,
      file: files[0],
      uploadMode: options.uploadMode,
      preferredChannel: options.preferredChannel,
      verifyTimeoutMs: options.verifyTimeoutMs,
      doc: options.doc
    })
  }

  const doc = options.doc ?? document
  const { adapter, uploadMode, preferredChannel } = options
  const editor = adapter.findEditor(doc)
  const scope = adapter.findUploadScope(editor, doc)

  // Fast batch path when `input` channel is active/preferred and the page exposes a multi-file input accepting all files
  const channels = buildChannelOrder(uploadMode, adapter.defaultOrder, preferredChannel)
  let batchInputFailed = false
  if (channels[0] === 'input') {
    const totalSize = files.reduce((s, f) => s + f.size, 0)
    const watchMs = computeDynamicTimeoutMs(totalSize, options.verifyTimeoutMs)
    const watcher = waitForAttachmentConfirmation(scope, adapter, files[0].name, editor, watchMs)
    const attempt = dispatchInputChannelMany(scope, files, doc)
    if (attempt.ok) {
      setTimeout(() => attempt.release(), 5000)
      const confirmed = await watcher.promise
      if (confirmed) {
        return { ok: true, confirmation: 'confirmed', strategy: 'input', injectedCount: files.length, failedCount: 0 }
      }
      if (uploadMode !== 'auto') {
        return {
          ok: false,
          confirmation: 'unverified',
          strategy: 'input',
          injectedCount: 0,
          failedCount: files.length,
          error: `已通过 input 批量派发 ${files.length} 个文件到 ${adapter.displayName}，但未检测到页面附件确认；请检查页面是否已挂载或在侧边栏切换投递模式重试`
        }
      }
      batchInputFailed = true
    } else {
      watcher.cancel()
    }
  }

  // Deliver sequentially using the confirmed winning channel from file #1 so sites that only read dt.files[0] receive every attachment cleanly!
  // Exclude `input` when batch input already dispatched without confirmation to avoid duplicate uploads.
  const excludedChannels: DeliveryChannel[] | undefined = batchInputFailed ? ['input'] : undefined
  let winningChannel = batchInputFailed && preferredChannel === 'input' ? undefined : preferredChannel
  let injectedCount = 0
  let lastError: string | undefined
  let lastConfirmation: DeliveryConfirmation | undefined

  for (let i = 0; i < files.length; i++) {
    if (i > 0) {
      await new Promise((r) => setTimeout(r, 220))
    }
    const res = await deliverFileToPage({
      adapter,
      file: files[i],
      uploadMode,
      preferredChannel: winningChannel,
      excludeChannels: excludedChannels,
      verifyTimeoutMs: options.verifyTimeoutMs,
      doc
    })
    if (res.ok) {
      injectedCount++
      if (res.strategy) winningChannel = res.strategy
    } else {
      lastError = res.error
      lastConfirmation = res.confirmation
    }
  }

  const failedCount = files.length - injectedCount
  if (injectedCount > 0) {
    return {
      ok: true,
      confirmation: 'confirmed',
      strategy: winningChannel,
      injectedCount,
      failedCount,
      ...(failedCount > 0 && lastError ? { error: lastError } : {})
    }
  }
  return {
    ok: false,
    confirmation: lastConfirmation ?? 'failed',
    injectedCount: 0,
    failedCount: files.length,
    error: lastError || '多文件注入失败'
  }
}
