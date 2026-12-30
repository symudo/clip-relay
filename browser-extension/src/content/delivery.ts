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

export interface DeliverFileResult {
  ok: boolean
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
      Object.defineProperty(input, 'files', { value: dt.files, configurable: true })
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

const BASE_OBSERVED_ATTRIBUTES = [
  'title',
  'aria-label',
  'class',
  'role',
  'data-testid',
  'data-test-id',
  'contenteditable'
] as const

const INCREMENTAL_NODE_BUDGET = 200
const LARGE_REMOVAL_THRESHOLD = 16
const FALLBACK_THROTTLE_MS = 120

export function buildAttributeFilter(adapter: SiteAdapter): string[] {
  const attrs = new Set<string>(BASE_OBSERVED_ATTRIBUTES)
  const selectors = [...adapter.attachmentPreviewSelectors, ...adapter.progressSelectors]
  for (const selector of selectors) {
    const attrMatches = selector.matchAll(/\[\s*([a-zA-Z_][\w-]*)/g)
    for (const match of attrMatches) {
      if (match[1]) attrs.add(match[1].toLowerCase())
    }
    if (selector.includes('.')) attrs.add('class')
    if (selector.includes('#')) attrs.add('id')
  }
  return Array.from(attrs)
}

function isExcludedNode(node: Element, editor: HTMLElement | null, allowInsideEditor = false): boolean {
  if (node.closest?.(`#${OVERLAY_HOST_ID}`)) return true
  if (editor) {
    if (node === editor) return true
    if (!allowInsideEditor && editor.contains(node)) return true
  }
  return false
}

function isExcludedSubtreeRoot(node: Element, editor: HTMLElement | null, allowInsideEditor = false): boolean {
  if (node.closest?.(`#${OVERLAY_HOST_ID}`)) return true
  if (editor && !allowInsideEditor && (node === editor || editor.contains(node))) return true
  return false
}

function matchesSelectorSafe(el: Element, selector: string): boolean {
  if (!selector) return false
  try {
    return el.matches(selector)
  } catch {
    return false
  }
}

function collectSignals(
  scope: HTMLElement,
  selectors: string[],
  editor: HTMLElement | null,
  allowInsideEditor = false
): Set<Element> {
  const matched = new Set<Element>()
  if (selectors.length === 0) return matched
  const combined = selectors.join(', ')
  try {
    for (const el of Array.from(scope.querySelectorAll(combined))) {
      if (!isExcludedNode(el, editor, allowInsideEditor)) matched.add(el)
    }
  } catch {}
  return matched
}

function countSignals(
  scope: HTMLElement,
  selectors: string[],
  editor: HTMLElement | null,
  allowInsideEditor = false
): number {
  return collectSignals(scope, selectors, editor, allowInsideEditor).size
}

interface FileNameMatcher {
  needle: string
  stem: string
  attrQuery: string
  useAttrQuery: boolean
  useStemForText: boolean
  matchesAttr: (el: Element) => boolean
  matchesText: (value: string | null) => boolean
}

function createFileNameMatcher(fileName: string): FileNameMatcher {
  const needle = fileName.toLowerCase()
  const stem = needle.replace(/\.[^.]+$/, '')
  const attrQuery = stem.length >= 4 ? stem : needle
  const useAttrQuery = attrQuery.length >= 3
  const useStemForText = stem.length >= 6

  return {
    needle,
    stem,
    attrQuery,
    useAttrQuery,
    useStemForText,
    matchesAttr(el: Element): boolean {
      if (!useAttrQuery) return false
      const title = el.getAttribute('title')
      if (title?.toLowerCase().includes(attrQuery)) return true
      const ariaLabel = el.getAttribute('aria-label')
      if (ariaLabel?.toLowerCase().includes(attrQuery)) return true
      return false
    },
    matchesText(value: string | null): boolean {
      if (!value) return false
      const txt = value.toLowerCase()
      return txt.includes(needle) || (useStemForText && txt.includes(stem))
    }
  }
}

function collectFileNameMentions(
  scope: HTMLElement,
  matcher: FileNameMatcher,
  editor: HTMLElement | null,
  allowInsideEditor = false
): { attrNodes: Set<Element>; textNodes: Set<Text> } {
  const attrNodes = new Set<Element>()
  const textNodes = new Set<Text>()

  if (isExcludedSubtreeRoot(scope, editor, allowInsideEditor)) {
    return { attrNodes, textNodes }
  }

  try {
    if (matcher.useAttrQuery) {
      const attrSel = `[title*="${escapeCssAttr(matcher.attrQuery)}" i], [aria-label*="${escapeCssAttr(matcher.attrQuery)}" i]`
      for (const el of Array.from(scope.querySelectorAll(attrSel))) {
        if (!isExcludedNode(el, editor, allowInsideEditor)) attrNodes.add(el)
      }
    }
  } catch {}

  const walker = scope.ownerDocument.createTreeWalker(scope, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, {
    acceptNode(node) {
      if (node.nodeType === 1) {
        const el = node as Element
        if (el.id === OVERLAY_HOST_ID) return NodeFilter.FILTER_REJECT
        if (editor && !allowInsideEditor && el === editor) return NodeFilter.FILTER_REJECT
        return NodeFilter.FILTER_SKIP
      }
      if (node.nodeType === 3) {
        const parentEl = node.parentElement
        if (!parentEl) return NodeFilter.FILTER_SKIP
        if (editor && allowInsideEditor && parentEl === editor) return NodeFilter.FILTER_SKIP
        return NodeFilter.FILTER_ACCEPT
      }
      return NodeFilter.FILTER_SKIP
    }
  })

  let current = walker.nextNode()
  while (current) {
    if (matcher.matchesText(current.nodeValue)) {
      textNodes.add(current as Text)
    }
    current = walker.nextNode()
  }
  return { attrNodes, textNodes }
}

function countFileNameMentions(
  scope: HTMLElement,
  fileName: string,
  editor: HTMLElement | null,
  allowInsideEditor = false,
  matcher: FileNameMatcher = createFileNameMatcher(fileName)
): number {
  const { attrNodes, textNodes } = collectFileNameMentions(scope, matcher, editor, allowInsideEditor)
  return attrNodes.size + textNodes.size
}

export function waitForAttachmentConfirmation(
  scope: HTMLElement,
  adapter: SiteAdapter,
  fileName: string,
  editor: HTMLElement | null,
  timeoutMs: number
): { promise: Promise<boolean>; cancel: () => void } {
  const allowInside = Boolean(adapter.allowAttachmentSignalsInsideEditor)
  const previewSelector = adapter.attachmentPreviewSelectors.join(', ')
  const progressSelector = adapter.progressSelectors.join(', ')
  const matcher = createFileNameMatcher(fileName)

  const baselinePreviewNodes = collectSignals(scope, adapter.attachmentPreviewSelectors, editor, allowInside)
  const baselineProgressNodes = collectSignals(scope, adapter.progressSelectors, editor, allowInside)
  const baselineNameMentions = collectFileNameMentions(scope, matcher, editor, allowInside)

  const baselinePreviews = baselinePreviewNodes.size
  const baselineProgress = baselineProgressNodes.size
  const baselineNames = baselineNameMentions.attrNodes.size + baselineNameMentions.textNodes.size
  const attributeFilter = buildAttributeFilter(adapter)

  const check = (): boolean => {
    if (countSignals(scope, adapter.attachmentPreviewSelectors, editor, allowInside) > baselinePreviews) return true
    if (countSignals(scope, adapter.progressSelectors, editor, allowInside) > baselineProgress) return true
    if (countFileNameMentions(scope, fileName, editor, allowInside, matcher) > baselineNames) return true
    return false
  }

  const allBaselineSignalsIntact = (baselineSet: Set<Element>, selector: string): boolean => {
    for (const el of baselineSet) {
      if (!scope.contains(el) || isExcludedNode(el, editor, allowInside) || !matchesSelectorSafe(el, selector)) {
        return false
      }
    }
    return true
  }

  const allBaselineNamesIntact = (): boolean => {
    for (const el of baselineNameMentions.attrNodes) {
      if (!scope.contains(el) || isExcludedNode(el, editor, allowInside) || !matcher.matchesAttr(el)) {
        return false
      }
    }
    for (const textNode of baselineNameMentions.textNodes) {
      const parentEl = textNode.parentElement
      if (
        !scope.contains(textNode) ||
        !parentEl ||
        isExcludedNode(parentEl, editor, allowInside) ||
        !matcher.matchesText(textNode.nodeValue)
      ) {
        return false
      }
    }
    return true
  }

  let cleanup: () => void = () => {}
  const promise = new Promise<boolean>((resolve) => {
    let done = false
    let timer: ReturnType<typeof setTimeout> | null = null
    let fallbackTimer: ReturnType<typeof setTimeout> | null = null

    const finish = (result: boolean) => {
      if (done) return
      done = true
      observer.disconnect()
      if (timer !== null) {
        clearTimeout(timer)
        timer = null
      }
      if (fallbackTimer !== null) {
        clearTimeout(fallbackTimer)
        fallbackTimer = null
      }
      resolve(result)
    }

    const scheduleFallbackCheck = () => {
      if (done || fallbackTimer !== null) return
      fallbackTimer = setTimeout(() => {
        fallbackTimer = null
        if (done) return
        if (check()) finish(true)
      }, FALLBACK_THROTTLE_MS)
    }

    const inspectRecords = (records: MutationRecord[]): { confirmed: boolean; needsFallback: boolean } => {
      let budget = INCREMENTAL_NODE_BUDGET
      let needsFallback = false

      const confirmPreview = (el: Element): boolean => {
        if (baselinePreviewNodes.has(el)) return false
        if (baselinePreviews === 0 || allBaselineSignalsIntact(baselinePreviewNodes, previewSelector)) {
          return true
        }
        needsFallback = true
        return false
      }

      const confirmProgress = (el: Element): boolean => {
        if (baselineProgressNodes.has(el)) return false
        if (baselineProgress === 0 || allBaselineSignalsIntact(baselineProgressNodes, progressSelector)) {
          return true
        }
        needsFallback = true
        return false
      }

      const confirmNameAttr = (el: Element): boolean => {
        if (baselineNameMentions.attrNodes.has(el)) return false
        if (baselineNames === 0 || allBaselineNamesIntact()) {
          return true
        }
        needsFallback = true
        return false
      }

      const confirmNameText = (textNode: Text): boolean => {
        if (baselineNameMentions.textNodes.has(textNode)) return false
        if (baselineNames === 0 || allBaselineNamesIntact()) {
          return true
        }
        needsFallback = true
        return false
      }

      const inspectElementSignals = (el: Element, checkNameAttr: boolean): boolean => {
        if (matchesSelectorSafe(el, previewSelector) && confirmPreview(el)) return true
        if (matchesSelectorSafe(el, progressSelector) && confirmProgress(el)) return true
        if (checkNameAttr && matcher.matchesAttr(el) && confirmNameAttr(el)) return true
        return false
      }

      for (const record of records) {
        if (record.type === 'attributes') {
          if (record.target.nodeType !== 1) continue
          const el = record.target as Element
          if (el === scope) continue
          if (--budget < 0) {
            needsFallback = true
            break
          }
          if (!scope.contains(el) || isExcludedNode(el, editor, allowInside)) continue
          const checkNameAttr =
            record.attributeName === 'title' || record.attributeName === 'aria-label' || record.attributeName === null
          if (inspectElementSignals(el, checkNameAttr)) {
            return { confirmed: true, needsFallback: false }
          }
          continue
        }

        if (record.type === 'characterData') {
          if (record.target.nodeType !== 3) continue
          if (--budget < 0) {
            needsFallback = true
            break
          }
          const textNode = record.target as Text
          const parentEl = textNode.parentElement
          if (!parentEl || !scope.contains(textNode) || isExcludedNode(parentEl, editor, allowInside)) continue
          if (matcher.matchesText(textNode.nodeValue) && confirmNameText(textNode)) {
            return { confirmed: true, needsFallback: false }
          }
          continue
        }

        if (record.type === 'childList') {
          if (record.addedNodes.length === 0) continue
          if (record.removedNodes.length >= LARGE_REMOVAL_THRESHOLD) {
            needsFallback = true
            continue
          }
          if (record.target.nodeType === 1 && isExcludedSubtreeRoot(record.target as Element, editor, allowInside)) {
            continue
          }

          for (const added of Array.from(record.addedNodes)) {
            if (!scope.contains(added)) continue

            if (added.nodeType === 3) {
              if (--budget < 0) {
                needsFallback = true
                break
              }
              const textNode = added as Text
              const parentEl = textNode.parentElement
              if (!parentEl || isExcludedNode(parentEl, editor, allowInside)) continue
              if (matcher.matchesText(textNode.nodeValue) && confirmNameText(textNode)) {
                return { confirmed: true, needsFallback: false }
              }
              continue
            }

            if (added.nodeType !== 1) continue

            const stack: Node[] = [added]
            while (stack.length > 0) {
              const current = stack.pop()
              if (!current) break
              if (--budget < 0) {
                needsFallback = true
                break
              }
              if (current.nodeType === 1) {
                const el = current as Element
                if (el.id === OVERLAY_HOST_ID) continue
                if (editor && !allowInside && el === editor) continue
                if (el !== editor && inspectElementSignals(el, true)) {
                  return { confirmed: true, needsFallback: false }
                }
                for (let child = el.firstChild; child; child = child.nextSibling) {
                  if (child.nodeType === 1 || child.nodeType === 3) {
                    stack.push(child)
                  }
                }
              } else if (current.nodeType === 3) {
                const parentEl = current.parentElement
                if (parentEl && parentEl !== editor && matcher.matchesText(current.nodeValue)) {
                  if (confirmNameText(current as Text)) {
                    return { confirmed: true, needsFallback: false }
                  }
                }
              }
            }
            if (budget < 0) break
          }
          if (budget < 0) break
        }
      }

      return { confirmed: false, needsFallback }
    }

    const observer = new MutationObserver((records) => {
      if (done) return
      const { confirmed, needsFallback } = inspectRecords(records)
      if (confirmed) {
        finish(true)
        return
      }
      if (needsFallback) {
        scheduleFallbackCheck()
      }
    })
    cleanup = () => finish(false)
    try {
      observer.observe(scope, {
        childList: true,
        subtree: true,
        attributes: true,
        attributeFilter,
        characterData: true
      })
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
    return { ok: false, error: `未找到 ${adapter.displayName} 输入框或文件上传入口` }
  }

  const rawChannels = buildChannelOrder(uploadMode, adapter.defaultOrder, preferredChannel)
  const excluded = options.excludeChannels?.length ? new Set(options.excludeChannels) : null
  const channels = excluded ? rawChannels.filter((ch) => !excluded.has(ch)) : rawChannels
  if (channels.length === 0) {
    return {
      ok: false,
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
      return { ok: true, strategy: channel, injectedCount: 1 }
    }

    if (uploadMode !== 'auto') {
      return { ok: true, strategy: channel, injectedCount: 1 }
    }
  }

  return {
    ok: false,
    error: `未检测到 ${adapter.displayName} 附件挂载，请在侧边栏切换投递模式后重试`
  }
}

export async function deliverFilesToPage(options: DeliverFilesOptions): Promise<DeliverFileResult> {
  const { files } = options
  if (files.length === 0) return { ok: false, error: '没有可注入的文件' }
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
      if (confirmed || uploadMode !== 'auto') {
        return { ok: true, strategy: 'input', injectedCount: files.length, failedCount: 0 }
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
    }
  }

  const failedCount = files.length - injectedCount
  if (injectedCount > 0) {
    return {
      ok: true,
      strategy: winningChannel,
      injectedCount,
      failedCount,
      ...(failedCount > 0 && lastError ? { error: lastError } : {})
    }
  }
  return { ok: false, injectedCount: 0, failedCount: files.length, error: lastError || '多文件注入失败' }
}
