import { ArchivePartReassembler, bytesToBase64, probeArchiveEnvelope } from '../../../protocol/ts/archiveEnvelope'
import {
  estimateBlockClipForChat,
  isSensitivePath,
  mergeParsedFiles,
  normalizePath,
  parseBlockClipText
} from '../../../protocol/ts/blockclipParser'
import { formatBytes, makeTextFileName, utf8ByteLength } from '../../../protocol/ts/fileNaming'
import { buildSingleMarkdownText } from '../../../protocol/ts/markdownPacker'
import {
  type ExtractedZipFile,
  inferLanguageFromPath,
  inferMimeFromPath,
  readZipArchive
} from '../../../protocol/ts/zipReader'
import {
  buildRestoreAttachments,
  restoreZipBytesToAttachments,
  splitPlainTextAttachment
} from '../shared/archiveRestore'
import { extApi, sendRuntimeMessage, sessionStorageGet, sessionStorageRemove } from '../shared/browserApi'
import { LAST_BG_ERROR_SESSION_KEY, type PersistedBgError } from '../shared/messages'
import {
  DEFAULT_SETTINGS,
  type ExtensionSettings,
  loadSettings,
  type RestoreMode,
  SETTINGS_STORAGE_KEY,
  sanitizeSettings,
  saveSettings,
  type ThemeMode,
  type UploadMode
} from '../shared/settings'

const isDemoMode = new URLSearchParams(location.search).get('demo') === '1'

interface WorkbenchItem {
  id: string
  relativePath: string
  bytes: Uint8Array
  isBinary: boolean
  isMedia: boolean
  isSensitive: boolean
  mimeType: string
  language: string
  textContent?: string
  snippetCount: number
}

const DEMO_ITEMS: WorkbenchItem[] = [
  {
    id: 'demo-1',
    relativePath: 'src/app/index.ts',
    bytes: new TextEncoder().encode('export function boot() {\n  console.log("ClipRelay ready")\n}\n'),
    isBinary: false,
    isMedia: false,
    isSensitive: false,
    mimeType: 'text/typescript',
    language: 'typescript',
    textContent: 'export function boot() {\n  console.log("ClipRelay ready")\n}\n',
    snippetCount: 1
  },
  {
    id: 'demo-2',
    relativePath: 'assets/ui-bug.png',
    bytes: new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13]),
    isBinary: true,
    isMedia: true,
    isSensitive: false,
    mimeType: 'image/png',
    language: 'png',
    snippetCount: 1
  },
  {
    id: 'demo-3',
    relativePath: 'docs/architecture.pdf',
    bytes: new TextEncoder().encode('%PDF-1.7\n%%EOF\n'),
    isBinary: true,
    isMedia: true,
    isSensitive: false,
    mimeType: 'application/pdf',
    language: 'pdf',
    snippetCount: 1
  },
  {
    id: 'demo-4',
    relativePath: '.env.local',
    bytes: new TextEncoder().encode('SECRET_KEY=demo\n'),
    isBinary: false,
    isMedia: false,
    isSensitive: true,
    mimeType: 'text/plain',
    language: 'dotenv',
    textContent: 'SECRET_KEY=demo\n',
    snippetCount: 1
  }
]

const $ = <T extends HTMLElement>(id: string): T => document.getElementById(id) as T

let settings: ExtensionSettings = { ...DEFAULT_SETTINGS }
let items: WorkbenchItem[] = []
const uncheckedIds = new Set<string>()
let itemSeq = 0
let lastArchiveSource: { bytes: Uint8Array; name: string; initialCount: number } | null = null
const reassembler = new ArchivePartReassembler()

type StatusState = 'idle' | 'loading' | 'success' | 'warning' | 'error'

function setStatus(text: string, state: StatusState = 'idle'): void {
  const bar = $('status-bar')
  bar.textContent = text
  bar.dataset.state = state
  bar.title = text
}

async function withButtonBusy<T>(
  btn: HTMLButtonElement | null,
  busyLabel: string | undefined,
  fn: () => Promise<T>
): Promise<T | undefined> {
  if (!btn) return await fn()
  if (btn.disabled) return undefined

  const span = btn.querySelector('span')
  const isIconOnly = !span && btn.classList.contains('btn-icon')
  const prevSpanText = span ? span.textContent : null
  const prevBtnText = !span && !isIconOnly ? btn.textContent : null
  const prevTitle = btn.title
  const prevAriaLabel = btn.getAttribute('aria-label')

  btn.disabled = true
  btn.classList.add('is-busy')
  btn.setAttribute('aria-busy', 'true')
  if (busyLabel) {
    if (span) {
      span.textContent = busyLabel
    } else if (isIconOnly) {
      btn.title = busyLabel
      btn.setAttribute('aria-label', busyLabel)
    } else {
      btn.textContent = busyLabel
    }
  }

  try {
    return await fn()
  } finally {
    btn.disabled = false
    btn.classList.remove('is-busy')
    btn.removeAttribute('aria-busy')
    if (busyLabel) {
      if (span) {
        span.textContent = prevSpanText
      } else if (isIconOnly) {
        btn.title = prevTitle
        if (prevAriaLabel === null) btn.removeAttribute('aria-label')
        else btn.setAttribute('aria-label', prevAriaLabel)
      } else {
        btn.textContent = prevBtnText
      }
    }
  }
}

function triggerDownload(bytes: Uint8Array, fileName: string, mimeType: string): void {
  const buf = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer
  const blob = new Blob([buf], { type: mimeType || 'application/octet-stream' })
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = url
  a.download = fileName
  a.click()
  setTimeout(() => URL.revokeObjectURL(url), 30_000)
}

function updateMultipartBanner(activeId?: string): void {
  const pending = reassembler.getPending(activeId) || reassembler.getPending()
  const banner = $('multipart-banner')
  if (!pending) {
    banner.classList.add('hidden')
    return
  }
  banner.classList.remove('hidden')
  const missing: number[] = []
  for (let i = 1; i <= pending.total; i++) {
    if (!pending.receivedParts.includes(i)) missing.push(i)
  }
  $('multipart-title').textContent = `正在接收分片：${pending.name}`
  $('multipart-progress-text').textContent =
    `已接收 ${pending.receivedParts.length} / ${pending.total} 片（总计 ${formatBytes(pending.rawSize)} · 还差第 ${missing.join(', ')} 片）`
}

function mergeIntoWorkbench(incoming: WorkbenchItem[]): number {
  const byPath = new Map<string, number>()
  items.forEach((it, idx) => byPath.set(it.relativePath, idx))
  let added = 0

  for (const next of incoming) {
    const clean = normalizePath(next.relativePath)
    if (!clean) continue
    const normalized: WorkbenchItem = {
      ...next,
      relativePath: clean,
      isSensitive: isSensitivePath(clean)
    }
    const existingIdx = byPath.get(clean)
    if (existingIdx !== undefined) {
      uncheckedIds.delete(items[existingIdx].id)
      items[existingIdx] = normalized
    } else {
      byPath.set(clean, items.length)
      items.push(normalized)
      added++
    }
    if (normalized.isSensitive && settings.excludeSensitiveByDefault) {
      uncheckedIds.add(normalized.id)
    }
  }
  renderFileList()
  return added
}

async function importArchiveEnvelope(rawText: string, switchToPackTab = false): Promise<'stored' | 'partial'> {
  const progress = await reassembler.pushText(rawText)
  updateMultipartBanner()
  if (!progress.complete || !progress.zipBytes) {
    setStatus(
      `📦 已接收分片 ${progress.receivedParts.length}/${progress.total} (${progress.name})，请继续复制下一片`,
      'loading'
    )
    return 'partial'
  }

  const extracted = await readZipArchive(progress.zipBytes)
  const incoming: WorkbenchItem[] = extracted.map((f) => ({
    id: `arc_${++itemSeq}`,
    relativePath: f.relativePath,
    bytes: f.bytes,
    isBinary: f.isBinary,
    isMedia: f.isMedia,
    isSensitive: f.isSensitive,
    mimeType: f.mimeType,
    language: f.language,
    textContent: f.textContent,
    snippetCount: 1
  }))

  const wasEmpty = items.length === 0
  mergeIntoWorkbench(incoming)
  lastArchiveSource = wasEmpty ? { bytes: progress.zipBytes, name: progress.name, initialCount: incoming.length } : null

  $('plain-fallback-bar').classList.add('hidden')
  if (switchToPackTab) activateTab('pack')
  const mediaCount = incoming.filter((i) => i.isMedia).length
  setStatus(
    `✅ 已无损还原 ${progress.name}：${incoming.length} 个文件${mediaCount > 0 ? `（含 ${mediaCount} 个图片/非文本）` : ''}`,
    'success'
  )
  return 'stored'
}

function importBlockClipText(rawText: string, switchToPackTab = false): number {
  const parsed = parseBlockClipText(rawText)
  const merged = mergeParsedFiles(parsed)
  if (merged.length === 0) return 0

  const encoder = new TextEncoder()
  const incoming: WorkbenchItem[] = merged.map((m) => ({
    id: `bc_${++itemSeq}`,
    relativePath: m.relativePath,
    bytes: encoder.encode(m.content),
    isBinary: m.isBinary,
    isMedia: m.isBinary,
    isSensitive: m.isSensitive,
    mimeType: 'text/plain',
    language: m.language,
    textContent: m.content,
    snippetCount: m.snippetCount
  }))
  lastArchiveSource = null
  mergeIntoWorkbench(incoming)
  $('plain-fallback-bar').classList.add('hidden')
  if (switchToPackTab) activateTab('pack')
  setStatus(`✅ 已解析 ${merged.length} 个代码文件（当前共 ${items.length} 个，可继续粘贴叠加）`, 'success')
  return merged.length
}

function addPlainTextAsSingleWorkbenchFile(rawText: string): void {
  if (!rawText.trim()) return
  const { fileName } = makeTextFileName(rawText, '', settings.defaultTextExt, settings.smartFileName)
  const bytes = new TextEncoder().encode(rawText)
  lastArchiveSource = null
  mergeIntoWorkbench([
    {
      id: `raw_${++itemSeq}`,
      relativePath: fileName,
      bytes,
      isBinary: false,
      isMedia: false,
      isSensitive: isSensitivePath(fileName),
      mimeType: inferMimeFromPath(fileName),
      language: inferLanguageFromPath(fileName),
      textContent: rawText,
      snippetCount: 1
    }
  ])
  $<HTMLTextAreaElement>('bc-paste-input').value = ''
  $('plain-fallback-bar').classList.add('hidden')
  setStatus(`✅ 已作为单文件 ${fileName} 加入列表（当前共 ${items.length} 个）`, 'success')
}

const prefersDarkMedia =
  typeof window !== 'undefined' && typeof window.matchMedia === 'function'
    ? window.matchMedia('(prefers-color-scheme: dark)')
    : null

const prefersReducedMotionMedia =
  typeof window !== 'undefined' && typeof window.matchMedia === 'function'
    ? window.matchMedia('(prefers-reduced-motion: reduce)')
    : null

function resolveEffectiveTheme(mode: ThemeMode): 'light' | 'dark' {
  if (mode === 'light' || mode === 'dark') return mode
  return prefersDarkMedia?.matches ? 'dark' : 'light'
}

const THEME_CACHE_KEY = 'cliprelay_theme_cache_v1'

function applyThemeDom(mode: ThemeMode): void {
  const effective = resolveEffectiveTheme(mode)
  document.documentElement.setAttribute('data-theme', effective)
  try {
    localStorage.setItem(THEME_CACHE_KEY, mode)
  } catch {}
  const colorSchemeMeta = document.querySelector<HTMLMetaElement>('meta[name="color-scheme"]')
  if (colorSchemeMeta) {
    colorSchemeMeta.content = mode === 'system' ? 'light dark' : mode
  }
  const themeColorMeta = document.querySelector<HTMLMetaElement>('meta[name="theme-color"]')
  if (themeColorMeta) {
    themeColorMeta.content = effective === 'dark' ? '#1C1C1E' : '#F5F5F7'
  }
  const toggleBtn = document.getElementById('btn-theme-toggle')
  if (toggleBtn) {
    toggleBtn.setAttribute('aria-label', effective === 'dark' ? '切换为浅色外观' : '切换为深色外观')
    toggleBtn.title = effective === 'dark' ? '切换为浅色外观' : '切换为深色外观'
  }
  document.querySelectorAll<HTMLButtonElement>('#theme-segmented .seg-item').forEach((btn) => {
    const active = btn.dataset.themeChoice === mode
    btn.classList.toggle('active', active)
    btn.setAttribute('aria-pressed', active ? 'true' : 'false')
  })
}

// Synchronously hydrate cached theme before first async storage read to eliminate FOUC
try {
  const cached = localStorage.getItem(THEME_CACHE_KEY)
  if (cached === 'light' || cached === 'dark' || cached === 'system') {
    applyThemeDom(cached)
  } else {
    applyThemeDom('system')
  }
} catch {
  applyThemeDom('system')
}

interface ViewTransitionLike {
  ready: Promise<void>
  finished: Promise<void>
  skipTransition?: () => void
}

let themeFallbackTimer: ReturnType<typeof setTimeout> | null = null
let activeThemeTransition: ViewTransitionLike | null = null
let themeTransitionSeq = 0

function applyThemeWithTransition(mode: ThemeMode, originEl: HTMLElement | null = null): void {
  const prevEffective = document.documentElement.getAttribute('data-theme')
  const nextEffective = resolveEffectiveTheme(mode)
  const reducedMotion = Boolean(prefersReducedMotionMedia?.matches)

  if (!prevEffective || prevEffective === nextEffective || reducedMotion) {
    applyThemeDom(mode)
    return
  }

  const startVT = (
    document as unknown as {
      startViewTransition?: (cb: () => void) => ViewTransitionLike
    }
  ).startViewTransition

  if (typeof startVT !== 'function') {
    const root = document.documentElement
    root.classList.add('theme-transitioning')
    applyThemeDom(mode)
    if (themeFallbackTimer !== null) clearTimeout(themeFallbackTimer)
    themeFallbackTimer = setTimeout(() => {
      root.classList.remove('theme-transitioning')
      themeFallbackTimer = null
    }, 220)
    return
  }

  if (activeThemeTransition) {
    try {
      activeThemeTransition.skipTransition?.()
    } catch {}
    activeThemeTransition = null
  }

  const root = document.documentElement
  const seq = ++themeTransitionSeq
  const useReveal = Boolean(originEl)
  let cx = window.innerWidth / 2
  let cy = 0
  if (originEl) {
    const rect = originEl.getBoundingClientRect()
    cx = rect.left + rect.width / 2
    cy = rect.top + rect.height / 2
  }
  const endRadius = Math.hypot(Math.max(cx, window.innerWidth - cx), Math.max(cy, window.innerHeight - cy))

  root.classList.toggle('theme-reveal', useReveal)
  let vt: ViewTransitionLike
  try {
    vt = startVT.call(document, () => {
      applyThemeDom(mode)
    })
  } catch {
    root.classList.remove('theme-reveal')
    applyThemeDom(mode)
    return
  }

  activeThemeTransition = vt
  if (useReveal) {
    vt.ready
      .then(() => {
        if (seq !== themeTransitionSeq) return
        root.animate(
          {
            clipPath: [`circle(0px at ${cx}px ${cy}px)`, `circle(${endRadius}px at ${cx}px ${cy}px)`]
          },
          {
            duration: 340,
            easing: 'cubic-bezier(0.22, 1, 0.36, 1)',
            pseudoElement: '::view-transition-new(root)'
          }
        )
      })
      .catch(() => {})
  }
  vt.finished
    .catch(() => {})
    .finally(() => {
      if (seq === themeTransitionSeq) {
        root.classList.remove('theme-reveal')
        if (activeThemeTransition === vt) activeThemeTransition = null
      }
    })
}

function getMaxAttachmentBytes(): number {
  return settings.maxAttachmentSizeMb > 0 ? settings.maxAttachmentSizeMb * 1024 * 1024 : 0
}

function syncAttachmentLimitUi(): void {
  const input = document.getElementById('set-max-attachment-mb') as HTMLInputElement | null
  if (input && document.activeElement !== input) {
    input.value = String(settings.maxAttachmentSizeMb)
  }
  document.querySelectorAll<HTMLButtonElement>('#attachment-limit-presets .preset-pill').forEach((btn) => {
    const val = Number(btn.dataset.limitMb)
    const active = val === settings.maxAttachmentSizeMb
    btn.classList.toggle('active', active)
    btn.setAttribute('aria-pressed', active ? 'true' : 'false')
  })
}

function syncModeUi(animateTheme = false, themeOrigin: HTMLElement | null = null): void {
  document.querySelectorAll<HTMLButtonElement>('#mode-segmented .seg-item').forEach((btn) => {
    const active = btn.dataset.mode === settings.restoreMode
    btn.classList.toggle('active', active)
    btn.setAttribute('aria-pressed', active ? 'true' : 'false')
  })
  $<HTMLSelectElement>('set-restore-mode').value = settings.restoreMode
  syncAttachmentLimitUi()
  if (animateTheme) {
    applyThemeWithTransition(settings.themeMode, themeOrigin)
  } else {
    applyThemeDom(settings.themeMode)
  }
  syncWorkbenchSummary()
}

function getChosenItems(): WorkbenchItem[] {
  return items.filter((i) => !uncheckedIds.has(i.id))
}

function createLucideTile(item: WorkbenchItem): HTMLSpanElement {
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

function syncWorkbenchSummary(): void {
  const checked = items.filter((i) => !uncheckedIds.has(i.id))
  const totalBytes = checked.reduce((sum, i) => sum + i.bytes.byteLength, 0)
  const mediaCount = checked.filter((i) => i.isMedia).length

  $('pack-count-label').textContent =
    `已选 ${checked.length} / ${items.length} 文件${mediaCount > 0 ? ` · 含 ${mediaCount} 媒体` : ''} · ${formatBytes(totalBytes)}`

  const sensitiveChecked = checked.filter((it) => it.isSensitive)
  const banner = $('sensitive-banner')
  if (sensitiveChecked.length > 0) {
    banner.classList.remove('hidden')
    $('sensitive-text').textContent = `包含 ${sensitiveChecked.length} 个敏感文件（如 .env / 密钥）`
  } else {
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

function renderFileList(): void {
  const container = $('file-list')
  container.replaceChildren()
  syncWorkbenchSummary()

  if (items.length === 0) {
    const empty = document.createElement('div')
    empty.className = 'empty-state'
    empty.textContent =
      '工作台为空。点上方「读剪贴板一键注入」或「读入列表」，即可无损还原 ClipRelay 归档（含完整目录树、代码、图片与 PDF）。'
    container.appendChild(empty)
    return
  }

  for (const item of items) {
    const row = document.createElement('label')
    row.className = `file-row${item.isSensitive ? ' sensitive' : ''}`

    const cb = document.createElement('input')
    cb.type = 'checkbox'
    cb.className = 'file-checkbox'
    cb.checked = !uncheckedIds.has(item.id)
    cb.addEventListener('change', () => {
      if (cb.checked) uncheckedIds.delete(item.id)
      else uncheckedIds.add(item.id)
      syncWorkbenchSummary()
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
    if (item.isSensitive) addTag('敏感', 'sensitive-tag')

    meta.append(pathEl, sub)
    row.append(cb, tile, meta)

    const rmBtn = document.createElement('button')
    rmBtn.type = 'button'
    rmBtn.className = 'row-remove-btn'
    rmBtn.title = '从列表移除'
    rmBtn.setAttribute('aria-label', `移除 ${item.relativePath}`)
    rmBtn.innerHTML =
      '<svg class="ic-xs" aria-hidden="true" viewBox="0 0 24 24"><path d="M18 6 6 18"/><path d="m6 6 12 12"/></svg>'
    rmBtn.addEventListener('click', (ev) => {
      ev.preventDefault()
      ev.stopPropagation()
      items = items.filter((x) => x.id !== item.id)
      uncheckedIds.delete(item.id)
      lastArchiveSource = null
      renderFileList()
    })
    row.appendChild(rmBtn)

    container.appendChild(row)
  }
}

const DIRECT_IPC_MAX_RAW_BYTES = 16 * 1024 * 1024
const IPC_CHUNK_RAW_BYTES = 12 * 1024 * 1024

async function injectAttachmentsIntoActiveTab(
  attachments: Array<{ fileName: string; mimeType: string; bytes: Uint8Array }>,
  summary: string,
  sourceLabel = 'ClipRelay'
): Promise<boolean> {
  const totalBytes = attachments.reduce((s, a) => s + a.bytes.byteLength, 0)
  if (isDemoMode) {
    const names = attachments.map((a) => a.fileName).join(', ')
    setStatus(`演示模式：已生成 ${attachments.length} 个附件 [${names}] (${formatBytes(totalBytes)})`, 'success')
    return true
  }
  try {
    let injectRes: {
      ok: boolean
      confirmation?: 'confirmed' | 'unverified' | 'failed'
      injectedCount?: number
      failedCount?: number
      strategy?: string
      error?: string
    }

    if (totalBytes <= DIRECT_IPC_MAX_RAW_BYTES) {
      setStatus(`正在注入 ${summary} (${formatBytes(totalBytes)})…`, 'loading')
      injectRes = await sendRuntimeMessage({
        type: 'bg:injectFiles',
        sourceLabel,
        files: attachments.map((a) => ({
          fileName: a.fileName,
          mimeType: a.mimeType,
          dataBase64: bytesToBase64(a.bytes)
        }))
      })
    } else {
      // Stream large payloads in <=12 MB raw (~16 MB Base64) chunks to stay far below Chrome's 64 MiB IPC ceiling
      const transferId = `tx_${Date.now()}_${Math.random().toString(36).slice(2, 8)}`
      injectRes = { ok: false, error: '分片注入未完成' }
      const totalChunkCount = attachments.reduce(
        (sum, att) => sum + Math.max(1, Math.ceil(att.bytes.byteLength / IPC_CHUNK_RAW_BYTES)),
        0
      )
      let sentChunks = 0
      for (let fileIndex = 0; fileIndex < attachments.length; fileIndex++) {
        const att = attachments[fileIndex]
        const totalChunks = Math.max(1, Math.ceil(att.bytes.byteLength / IPC_CHUNK_RAW_BYTES))
        for (let chunkIndex = 0; chunkIndex < totalChunks; chunkIndex++) {
          sentChunks++
          setStatus(
            `正在分片传输 ${att.fileName}（第 ${chunkIndex + 1}/${totalChunks} 片 · 总进度 ${sentChunks}/${totalChunkCount}）…`,
            'loading'
          )
          const start = chunkIndex * IPC_CHUNK_RAW_BYTES
          const slice = att.bytes.subarray(start, Math.min(att.bytes.byteLength, start + IPC_CHUNK_RAW_BYTES))
          injectRes = await sendRuntimeMessage({
            type: 'bg:injectFileChunk',
            transferId,
            fileIndex,
            fileCount: attachments.length,
            chunkIndex,
            totalChunks,
            fileName: att.fileName,
            mimeType: att.mimeType,
            dataBase64: bytesToBase64(slice),
            sourceLabel
          })
          if (!injectRes?.ok) break
        }
        if (!injectRes?.ok) break
      }
    }

    if (injectRes?.ok) {
      const okCount = injectRes.injectedCount ?? attachments.length
      const hasPartialFailure = Boolean(injectRes.failedCount && injectRes.failedCount > 0)
      const partialNote = hasPartialFailure ? `（失败 ${injectRes.failedCount} 个）` : ''
      setStatus(
        `${hasPartialFailure ? '⚠️' : '✅'} 已注入 ${summary}（${okCount}/${attachments.length} 个附件${partialNote} · ${formatBytes(totalBytes)} · ${injectRes.strategy || 'auto'}）`,
        hasPartialFailure ? 'warning' : 'success'
      )
      return true
    }
    if (injectRes?.confirmation === 'unverified') {
      setStatus(`⚠️ 未确认挂载：${injectRes.error || '请检查页面附件或切换投递模式重试'}`, 'warning')
      return false
    }
    setStatus(`⚠️ 页面未接受注入：${injectRes?.error || '请刷新 AI 网页后重试'}`, 'error')
    return false
  } catch (err) {
    const detail = err instanceof Error ? err.message : String(err)
    setStatus(`⚠️ 注入失败：${detail || '请先打开并刷新 AI 网页后重试'}`, 'error')
    return false
  }
}

async function handleWorkbenchExport(downloadOnly: boolean): Promise<void> {
  const triggerBtn = $<HTMLButtonElement>(downloadOnly ? 'btn-download-pack' : 'btn-inject-pack')
  await withButtonBusy(triggerBtn, downloadOnly ? '正在导出…' : '正在注入…', async () => {
    try {
      const chosen = getChosenItems()
      if (chosen.length === 0) {
        setStatus('请先读入或粘贴并至少勾选 1 个文件', 'warning')
        return
      }
      setStatus(downloadOnly ? '正在打包导出文件…' : '正在准备注入附件…', 'loading')
      const customName = $<HTMLInputElement>('pack-custom-name').value.trim()
      const extracted: ExtractedZipFile[] = chosen.map((c) => ({
        relativePath: c.relativePath,
        bytes: c.bytes,
        isBinary: c.isBinary,
        isMedia: c.isMedia,
        isSensitive: c.isSensitive,
        mimeType: c.mimeType,
        language: c.language,
        textContent: c.textContent
      }))
      const canReuseRawZip =
        settings.restoreMode === 'zip' &&
        lastArchiveSource !== null &&
        chosen.length === lastArchiveSource.initialCount &&
        items.length === lastArchiveSource.initialCount

      const out = await buildRestoreAttachments(
        extracted,
        settings.restoreMode,
        customName,
        canReuseRawZip ? lastArchiveSource?.bytes : undefined,
        canReuseRawZip ? lastArchiveSource?.name : undefined,
        { maxAttachmentBytes: getMaxAttachmentBytes() }
      )

      if (downloadOnly) {
        for (const att of out.attachments) {
          triggerDownload(att.bytes, att.fileName, att.mimeType)
        }
        setStatus(`✅ 已导出 ${out.attachments.length} 个文件 (${out.summary})`, 'success')
      } else {
        await injectAttachmentsIntoActiveTab(out.attachments, out.summary, 'ClipRelay')
      }
    } catch (err) {
      setStatus(`❌ 导出失败：${err instanceof Error ? err.message : String(err)}`, 'error')
    }
  })
}

async function handleClipboardQuickInject(): Promise<void> {
  await withButtonBusy($<HTMLButtonElement>('btn-clip-quick-inject'), '正在注入…', async () => {
    try {
      setStatus('正在读取剪贴板…', 'loading')
      let txt = ''
      if (isDemoMode) {
        // Demo: build quick output directly from current demo items or synthetic snippet
        const chosen = getChosenItems()
        if (chosen.length > 0) {
          await handleWorkbenchExport(false)
          return
        }
        txt = 'File: src/quick.ts\n```ts\nexport const quick = true\n```\n'
      } else {
        try {
          txt = await navigator.clipboard.readText()
        } catch {
          $<HTMLTextAreaElement>('bc-paste-input').focus()
          setStatus('无法自动读取剪贴板，请直接点击下方粘贴框按 Ctrl+V', 'warning')
          return
        }
      }

      if (!txt?.trim()) {
        setStatus('剪贴板为空，请先从 ClipRelay 中转站或 IDE 复制内容', 'warning')
        return
      }

      // 1. CR-ARCHIVE-V1 envelope (single-part or multi-part)
      if (probeArchiveEnvelope(txt).match) {
        const progress = await reassembler.pushText(txt)
        updateMultipartBanner(progress.id)
        if (!progress.complete || !progress.zipBytes) {
          setStatus(
            `📦 已接收分片 ${progress.receivedParts.length}/${progress.total} (${progress.name})，请复制下一片后再点此按钮`,
            'loading'
          )
          return
        }
        const customName = $<HTMLInputElement>('pack-custom-name').value.trim()
        const restored = await restoreZipBytesToAttachments(
          progress.zipBytes,
          progress.name,
          settings.restoreMode,
          settings.excludeSensitiveByDefault,
          customName,
          { maxAttachmentBytes: getMaxAttachmentBytes() }
        )
        await injectAttachmentsIntoActiveTab(restored.attachments, restored.summary, 'Archive')
        return
      }

      // 2. Classic BlockClip text (guard against ordinary logs/prose mentioning `File:`)
      if (estimateBlockClipForChat(txt, 1).match) {
        const parsed = parseBlockClipText(txt)
        let merged = mergeParsedFiles(parsed)
        if (merged.length > 0) {
          if (settings.skipBinaryPlaceholders) merged = merged.filter((m) => !m.isBinary)
          if (settings.excludeSensitiveByDefault) merged = merged.filter((m) => !m.isSensitive)
          if (merged.length === 0) {
            setStatus('剪贴板中仅有敏感/占位文件，请点「📋 读入工作台」手动勾选', 'warning')
            return
          }
          const enc = new TextEncoder()
          const extracted: ExtractedZipFile[] = merged.map((m) => ({
            relativePath: m.relativePath,
            bytes: enc.encode(m.content),
            isBinary: m.isBinary,
            isMedia: m.isBinary,
            isSensitive: m.isSensitive,
            mimeType: 'text/plain',
            language: m.language,
            textContent: m.content
          }))
          const customName = $<HTMLInputElement>('pack-custom-name').value.trim()
          const restored = await buildRestoreAttachments(
            extracted,
            settings.restoreMode,
            customName,
            undefined,
            undefined,
            {
              maxAttachmentBytes: getMaxAttachmentBytes()
            }
          )
          await injectAttachmentsIntoActiveTab(restored.attachments, restored.summary, 'BlockClip')
          return
        }
      }

      // 3. Plain text fallback -> file attachment(s) respecting single-attachment size limit
      const { fileName } = makeTextFileName(txt, '', settings.defaultTextExt, settings.smartFileName)
      const attachments = splitPlainTextAttachment(txt, fileName, getMaxAttachmentBytes())
      const summary =
        attachments.length > 1
          ? `${fileName} (按 ≤${settings.maxAttachmentSizeMb} MB 拆分为 ${attachments.length} 份)`
          : fileName
      await injectAttachmentsIntoActiveTab(attachments, summary, 'Text')
    } catch (err) {
      updateMultipartBanner()
      setStatus(`❌ 剪贴板解析失败：${err instanceof Error ? err.message : String(err)}`, 'error')
    }
  })
}

async function handleReadClipboardIntoWorkbench(triggerBtn?: HTMLButtonElement | null): Promise<void> {
  await withButtonBusy(triggerBtn ?? $<HTMLButtonElement>('btn-paste-bc'), '正在读取…', async () => {
    setStatus('正在读取剪贴板…', 'loading')
    let txt: string
    try {
      txt = await navigator.clipboard.readText()
    } catch {
      $<HTMLTextAreaElement>('bc-paste-input').focus()
      setStatus('自动读剪贴板受限，请直接点击粘贴框按 Ctrl+V', 'warning')
      return
    }

    if (!txt?.trim()) {
      setStatus('剪贴板为空', 'warning')
      return
    }
    try {
      if (probeArchiveEnvelope(txt).match) {
        await importArchiveEnvelope(txt, true)
        return
      }
      const count = importBlockClipText(txt, true)
      if (count === 0) {
        $<HTMLTextAreaElement>('bc-paste-input').value = txt
        $('plain-fallback-bar').classList.remove('hidden')
        setStatus('未识别为归档或 BlockClip 多文件格式，可点「作为单文件加入列表」或转到「长文本转文件」', 'warning')
      }
    } catch (err) {
      updateMultipartBanner()
      setStatus(`❌ 解析失败：${err instanceof Error ? err.message : String(err)}`, 'error')
    }
  })
}

async function handleCopyMergedMarkdown(): Promise<void> {
  await withButtonBusy($<HTMLButtonElement>('btn-copy-md'), '复制中…', async () => {
    const chosen = getChosenItems()
    if (chosen.length === 0) {
      setStatus('请先读入并至少勾选 1 个文件', 'warning')
      return
    }
    const md = buildSingleMarkdownText(
      chosen.map((c) => ({
        relativePath: c.relativePath,
        language: c.language,
        content: c.textContent ?? '',
        isBinary: c.isBinary
      })),
      'ClipRelay Bundle'
    )
    try {
      await navigator.clipboard.writeText(md)
      setStatus(`✅ 已复制单文件 Markdown (${chosen.length} 文件 · ${formatBytes(utf8ByteLength(md))})`, 'success')
    } catch {
      $<HTMLTextAreaElement>('text-input').value = md
      updateTextStats()
      activateTab('text')
      setStatus('自动写剪贴板受限，已放入「长文本转文件」文本框供手动复制', 'warning')
    }
  })
}

async function tryParsePasteBox(triggerBtn?: HTMLButtonElement | null): Promise<void> {
  await withButtonBusy(triggerBtn ?? null, '解析中…', async () => {
    const pasteInput = $<HTMLTextAreaElement>('bc-paste-input')
    const raw = pasteInput.value
    if (!raw.trim()) {
      $('plain-fallback-bar').classList.add('hidden')
      return
    }
    try {
      if (probeArchiveEnvelope(raw).match) {
        setStatus('正在解析归档载荷…', 'loading')
        await importArchiveEnvelope(raw, false)
        pasteInput.value = ''
        $('plain-fallback-bar').classList.add('hidden')
        return
      }
      const count = importBlockClipText(raw, false)
      if (count > 0) {
        pasteInput.value = ''
        $('plain-fallback-bar').classList.add('hidden')
      } else {
        $('plain-fallback-bar').classList.remove('hidden')
        setStatus('未识别到归档信封或 File: 路径头，可点「作为单文件加入列表」或转到「长文本转文件」', 'warning')
      }
    } catch (err) {
      setStatus(`❌ 解析失败：${err instanceof Error ? err.message : String(err)}`, 'error')
    }
  })
}

function updateTextStats(): void {
  const text = $<HTMLTextAreaElement>('text-input').value
  const bytes = utf8ByteLength(text)
  const lines = text ? text.split('\n').length : 0
  $('text-stats').textContent = `${text.length.toLocaleString()} 字符 · ${lines} 行 · ${formatBytes(bytes)}`

  const arcProbe = probeArchiveEnvelope(text)
  const bcProbe = estimateBlockClipForChat(text, 200)
  const hint = $('text-bc-hint')
  if (arcProbe.match && arcProbe.header) {
    hint.classList.remove('hidden')
    $('text-bc-summary').textContent =
      `检测到 CR-ARCHIVE-V1 归档（${arcProbe.header.name} · 片 ${arcProbe.header.part}/${arcProbe.header.total}），建议转到工作台还原：`
  } else if (bcProbe.match) {
    hint.classList.remove('hidden')
    $('text-bc-summary').textContent =
      `检测到 BlockClip 代码格式（约 ${bcProbe.estimatedFiles} 个文件），可直接还原目录树：`
  } else {
    hint.classList.add('hidden')
  }
}

async function handleTextQuick(mode: RestoreMode, triggerBtn?: HTMLButtonElement | null): Promise<void> {
  await withButtonBusy(
    triggerBtn ?? $<HTMLButtonElement>(mode === 'zip' ? 'btn-text-bc-zip' : 'btn-text-bc-md'),
    '正在注入…',
    async () => {
      const raw = $<HTMLTextAreaElement>('text-input').value
      try {
        setStatus('正在打包并注入…', 'loading')
        if (probeArchiveEnvelope(raw).match) {
          const progress = await reassembler.pushText(raw)
          updateMultipartBanner()
          if (!progress.complete || !progress.zipBytes) {
            activateTab('pack')
            return
          }
          const customName = $<HTMLInputElement>('text-custom-name').value.trim()
          const restored = await restoreZipBytesToAttachments(
            progress.zipBytes,
            progress.name,
            mode,
            settings.excludeSensitiveByDefault,
            customName,
            { maxAttachmentBytes: getMaxAttachmentBytes() }
          )
          await injectAttachmentsIntoActiveTab(restored.attachments, restored.summary, 'Archive')
          return
        }

        const parsed = parseBlockClipText(raw)
        let merged = mergeParsedFiles(parsed)
        if (settings.skipBinaryPlaceholders) merged = merged.filter((m) => !m.isBinary)
        if (settings.excludeSensitiveByDefault) merged = merged.filter((m) => !m.isSensitive)
        if (merged.length === 0) {
          setStatus('未解析到有效代码块', 'warning')
          return
        }
        const enc = new TextEncoder()
        const extracted: ExtractedZipFile[] = merged.map((m) => ({
          relativePath: m.relativePath,
          bytes: enc.encode(m.content),
          isBinary: m.isBinary,
          isMedia: m.isBinary,
          isSensitive: m.isSensitive,
          mimeType: 'text/plain',
          language: m.language,
          textContent: m.content
        }))
        const customName = $<HTMLInputElement>('text-custom-name').value.trim()
        const restored = await buildRestoreAttachments(extracted, mode, customName, undefined, undefined, {
          maxAttachmentBytes: getMaxAttachmentBytes()
        })
        await injectAttachmentsIntoActiveTab(restored.attachments, restored.summary, 'Text')
      } catch (err) {
        setStatus(`❌ 处理失败：${err instanceof Error ? err.message : String(err)}`, 'error')
      }
    }
  )
}

async function handlePlainTextAction(downloadOnly: boolean): Promise<void> {
  const triggerBtn = $<HTMLButtonElement>(downloadOnly ? 'btn-download-text' : 'btn-inject-text')
  await withButtonBusy(triggerBtn, downloadOnly ? '正在导出…' : '正在注入…', async () => {
    const text = $<HTMLTextAreaElement>('text-input').value
    if (!text.trim()) {
      setStatus('请先粘贴文本内容', 'warning')
      return
    }
    const customName = $<HTMLInputElement>('text-custom-name').value.trim()
    const ext = $<HTMLSelectElement>('text-ext-select').value
    const { fileName } = makeTextFileName(text, customName, ext, settings.smartFileName)
    const attachments = splitPlainTextAttachment(text, fileName, getMaxAttachmentBytes())
    const totalBytes = attachments.reduce((sum, a) => sum + a.bytes.byteLength, 0)

    if (downloadOnly) {
      for (const att of attachments) {
        triggerDownload(att.bytes, att.fileName, att.mimeType)
      }
      setStatus(
        attachments.length > 1
          ? `✅ 已按 ≤${settings.maxAttachmentSizeMb} MB 拆分导出 ${attachments.length} 个文件 (${formatBytes(totalBytes)})`
          : `✅ 已导出 ${fileName} (${formatBytes(totalBytes)})`,
        'success'
      )
      return
    }
    if (isDemoMode) {
      setStatus(
        attachments.length > 1
          ? `演示模式：已按 ≤${settings.maxAttachmentSizeMb} MB 拆分为 ${attachments.length} 个附件`
          : `演示模式：已将 ${text.length} 字转为 ${fileName}`,
        'success'
      )
      return
    }

    const summary =
      attachments.length > 1
        ? `${fileName}（按 ≤${settings.maxAttachmentSizeMb} MB 拆分为 ${attachments.length} 份）`
        : fileName
    await injectAttachmentsIntoActiveTab(attachments, summary, 'Text')
  })
}

function activateTab(tabName: string): void {
  document.querySelectorAll<HTMLButtonElement>('.tabs .tab').forEach((t) => {
    const active = t.dataset.tab === tabName
    t.classList.toggle('active', active)
    if (active) t.setAttribute('aria-current', 'page')
    else t.removeAttribute('aria-current')
  })
  document.querySelectorAll<HTMLElement>('.tab-panel').forEach((p) => {
    p.classList.toggle('active', p.id === `panel-${tabName}`)
  })
}

function applySettingsToControls(animateTheme = false, themeOrigin: HTMLElement | null = null): void {
  syncModeUi(animateTheme, themeOrigin)
  $<HTMLSelectElement>('set-upload-mode').value = settings.uploadMode
  $<HTMLInputElement>('set-auto-long').checked = settings.autoInterceptLongText
  const thresholdInput = $<HTMLInputElement>('set-threshold')
  if (document.activeElement !== thresholdInput) {
    thresholdInput.value = String(settings.longTextThreshold)
  }
  $<HTMLInputElement>('set-auto-bc').checked = settings.autoInterceptBlockClip
  $<HTMLInputElement>('set-smart-name').checked = settings.smartFileName
  $<HTMLInputElement>('set-exclude-sensitive').checked = settings.excludeSensitiveByDefault
  $<HTMLInputElement>('set-skip-binary').checked = settings.skipBinaryPlaceholders
  $<HTMLSelectElement>('text-ext-select').value = settings.defaultTextExt
}

async function syncSettingsToUi(): Promise<void> {
  if (!isDemoMode) {
    try {
      // Read directly from extension storage.local (never depends on MV3 service worker wakeup!)
      settings = await loadSettings()
    } catch {
      try {
        const res = await sendRuntimeMessage<{ ok: boolean; settings?: ExtensionSettings }>({ type: 'bg:getSettings' })
        if (res?.settings) settings = res.settings
      } catch {}
    }
  }
  applySettingsToControls(false)
}

let settingsSaveQueue: Promise<void> = Promise.resolve()
let pendingSettingsSaves = 0

async function persistSettings(
  patch: Partial<ExtensionSettings>,
  uiOpts: { animateTheme?: boolean; themeOrigin?: HTMLElement | null } = {}
): Promise<void> {
  settings = { ...settings, ...patch }
  syncModeUi(Boolean(uiOpts.animateTheme), uiOpts.themeOrigin ?? null)
  if (isDemoMode) {
    const modeLabel = settings.restoreMode === 'zip' ? '完整目录树 .zip' : '代码 .md + 媒体独立附件'
    setStatus(`设置已保存（默认还原模式：${modeLabel}）`)
    return
  }

  pendingSettingsSaves++
  settingsSaveQueue = settingsSaveQueue.then(async () => {
    try {
      // Persist directly to storage.local so closing the sidepanel immediately never loses changes,
      // and proactively broadcast the fresh snapshot to open tabs for immediate paste consistency.
      settings = await saveSettings(patch)
      applySettingsToControls(false)
      void sendRuntimeMessage({ type: 'bg:broadcastSettings', settings }).catch(() => {})
      const modeLabel = settings.restoreMode === 'zip' ? '完整目录树 .zip' : '代码 .md + 媒体独立附件'
      setStatus(`设置已保存（默认还原模式：${modeLabel}）`, 'success')
    } catch (err) {
      setStatus(`❌ 设置保存失败：${err instanceof Error ? err.message : String(err)}`, 'error')
    } finally {
      pendingSettingsSaves = Math.max(0, pendingSettingsSaves - 1)
    }
  })
  await settingsSaveQueue
}

function bindEvents(): void {
  document.querySelectorAll<HTMLButtonElement>('.tabs .tab').forEach((btn) => {
    btn.addEventListener('click', () => activateTab(btn.dataset.tab || 'pack'))
  })

  $('btn-clear-all').addEventListener('click', () => {
    items = []
    uncheckedIds.clear()
    lastArchiveSource = null
    reassembler.clear()
    updateMultipartBanner()
    $<HTMLTextAreaElement>('bc-paste-input').value = ''
    $('plain-fallback-bar').classList.add('hidden')
    renderFileList()
    setStatus('已清空工作台')
  })

  $('btn-clip-quick-inject').addEventListener('click', () => void handleClipboardQuickInject())
  $('btn-paste-bc').addEventListener(
    'click',
    () => void handleReadClipboardIntoWorkbench($<HTMLButtonElement>('btn-paste-bc'))
  )
  $('btn-multipart-next').addEventListener(
    'click',
    () => void handleReadClipboardIntoWorkbench($<HTMLButtonElement>('btn-multipart-next'))
  )
  $('btn-multipart-cancel').addEventListener('click', () => {
    reassembler.clear()
    updateMultipartBanner()
    setStatus('已取消分片接收', 'idle')
  })

  const pasteInput = $<HTMLTextAreaElement>('bc-paste-input')
  pasteInput.addEventListener('paste', () => {
    setTimeout(() => void tryParsePasteBox(), 30)
  })
  pasteInput.addEventListener('input', () => {
    if (!pasteInput.value.trim()) $('plain-fallback-bar').classList.add('hidden')
  })
  $('btn-parse-bc').addEventListener('click', () => {
    if (!pasteInput.value.trim()) {
      pasteInput.focus()
      setStatus('请先粘贴归档信封或 BlockClip 代码', 'warning')
      return
    }
    void tryParsePasteBox($<HTMLButtonElement>('btn-parse-bc'))
  })
  $('btn-add-raw-as-file').addEventListener('click', () => addPlainTextAsSingleWorkbenchFile(pasteInput.value))
  $('btn-move-raw-to-text').addEventListener('click', () => {
    const raw = pasteInput.value
    pasteInput.value = ''
    $('plain-fallback-bar').classList.add('hidden')
    $<HTMLTextAreaElement>('text-input').value = raw
    updateTextStats()
    activateTab('text')
    setStatus('已转入「长文本转文件」')
  })

  $('btn-select-all').addEventListener('click', () => {
    for (const it of items) uncheckedIds.delete(it.id)
    renderFileList()
  })
  $('btn-select-none').addEventListener('click', () => {
    for (const it of items) {
      if (uncheckedIds.has(it.id)) uncheckedIds.delete(it.id)
      else uncheckedIds.add(it.id)
    }
    renderFileList()
  })
  $('btn-exclude-sensitive').addEventListener('click', () => {
    for (const it of items) {
      if (it.isSensitive) uncheckedIds.add(it.id)
    }
    renderFileList()
  })

  document.querySelectorAll<HTMLButtonElement>('#mode-segmented .seg-item').forEach((btn) => {
    btn.addEventListener('click', () => {
      const mode: RestoreMode = btn.dataset.mode === 'hybrid_md' ? 'hybrid_md' : 'zip'
      void persistSettings({ restoreMode: mode })
    })
  })
  $('set-restore-mode').addEventListener('change', (e) => {
    const mode: RestoreMode = (e.target as HTMLSelectElement).value === 'hybrid_md' ? 'hybrid_md' : 'zip'
    void persistSettings({ restoreMode: mode })
  })

  // macOS Light / Dark / Auto theme controls with View Transitions (Style A circular reveal + crossfade)
  const themeToggleBtn = $('btn-theme-toggle')
  themeToggleBtn.addEventListener('click', () => {
    const currentEffective = resolveEffectiveTheme(settings.themeMode)
    const targetEffective: 'light' | 'dark' = currentEffective === 'dark' ? 'light' : 'dark'
    const systemEffective: 'light' | 'dark' = prefersDarkMedia?.matches ? 'dark' : 'light'
    const nextMode: ThemeMode = targetEffective === systemEffective ? 'system' : targetEffective
    void persistSettings({ themeMode: nextMode }, { animateTheme: true, themeOrigin: themeToggleBtn })
  })
  document.querySelectorAll<HTMLButtonElement>('#theme-segmented .seg-item').forEach((btn) => {
    btn.addEventListener('click', () => {
      const choice = btn.dataset.themeChoice
      const nextMode: ThemeMode = choice === 'light' || choice === 'dark' ? choice : 'system'
      void persistSettings({ themeMode: nextMode }, { animateTheme: true })
    })
  })
  prefersDarkMedia?.addEventListener?.('change', () => {
    if (settings.themeMode === 'system') applyThemeWithTransition('system', null)
  })
  extApi?.storage?.onChanged?.addListener?.((changes: Record<string, any>, areaName?: string) => {
    if (areaName === 'session') {
      const nextErr = changes?.[LAST_BG_ERROR_SESSION_KEY]?.newValue as PersistedBgError | undefined
      if (nextErr?.message) {
        setStatus(`⚠️ 上次后台操作失败：${nextErr.message}`, 'error')
      }
      return
    }
    if (areaName && areaName !== 'local') return
    if (pendingSettingsSaves > 0) return
    const next = changes?.[SETTINGS_STORAGE_KEY]?.newValue
    if (next) {
      const parsed = sanitizeSettings(next)
      const themeChanged = resolveEffectiveTheme(parsed.themeMode) !== resolveEffectiveTheme(settings.themeMode)
      settings = parsed
      applySettingsToControls(themeChanged)
    }
  })

  // Single-attachment size limit presets & custom input (0 = unlimited)
  let limitTimer: ReturnType<typeof setTimeout> | null = null
  const saveLimitNow = () => {
    if (limitTimer !== null) {
      clearTimeout(limitTimer)
      limitTimer = null
    }
    const rawVal = Number($<HTMLInputElement>('set-max-attachment-mb').value)
    if (Number.isFinite(rawVal) && rawVal >= 0) {
      const clamped = Math.max(0, Math.min(500, Math.round(rawVal)))
      void persistSettings({ maxAttachmentSizeMb: clamped })
    }
  }
  $('set-max-attachment-mb').addEventListener('change', saveLimitNow)
  $('set-max-attachment-mb').addEventListener('input', () => {
    if (limitTimer !== null) clearTimeout(limitTimer)
    limitTimer = setTimeout(saveLimitNow, 250)
  })
  document.querySelectorAll<HTMLButtonElement>('#attachment-limit-presets .preset-pill').forEach((btn) => {
    btn.addEventListener('click', () => {
      const val = Number(btn.dataset.limitMb)
      if (Number.isFinite(val) && val >= 0) {
        $<HTMLInputElement>('set-max-attachment-mb').value = String(val)
        void persistSettings({ maxAttachmentSizeMb: val })
      }
    })
  })

  $('btn-inject-pack').addEventListener('click', () => void handleWorkbenchExport(false))
  $('btn-copy-md').addEventListener('click', () => void handleCopyMergedMarkdown())
  $('btn-download-pack').addEventListener('click', () => void handleWorkbenchExport(true))

  // Tab 2: Long Text
  $('text-input').addEventListener('input', updateTextStats)
  $('btn-clear-text').addEventListener('click', () => {
    $<HTMLTextAreaElement>('text-input').value = ''
    updateTextStats()
  })
  $('btn-read-clipboard').addEventListener('click', () => {
    void withButtonBusy($<HTMLButtonElement>('btn-read-clipboard'), '读取中…', async () => {
      try {
        setStatus('正在读取剪贴板…', 'loading')
        const txt = await navigator.clipboard.readText()
        $<HTMLTextAreaElement>('text-input').value = txt
        updateTextStats()
        setStatus(`已读取剪贴板 (${txt.length.toLocaleString()} 字)`, 'success')
      } catch {
        $<HTMLTextAreaElement>('text-input').focus()
        setStatus('请直接点击下方文本框按 Ctrl+V 粘贴', 'warning')
      }
    })
  })
  $('btn-text-to-tree').addEventListener('click', () => {
    void withButtonBusy($<HTMLButtonElement>('btn-text-to-tree'), '解析中…', async () => {
      const raw = $<HTMLTextAreaElement>('text-input').value
      try {
        if (probeArchiveEnvelope(raw).match) await importArchiveEnvelope(raw, true)
        else importBlockClipText(raw, true)
      } catch (err) {
        updateMultipartBanner()
        setStatus(`❌ 解析失败：${err instanceof Error ? err.message : String(err)}`, 'error')
      }
    })
  })
  $('btn-text-bc-zip').addEventListener(
    'click',
    () => void handleTextQuick('zip', $<HTMLButtonElement>('btn-text-bc-zip'))
  )
  $('btn-text-bc-md').addEventListener(
    'click',
    () => void handleTextQuick('hybrid_md', $<HTMLButtonElement>('btn-text-bc-md'))
  )
  $('btn-inject-text').addEventListener('click', () => void handlePlainTextAction(false))
  $('btn-download-text').addEventListener('click', () => void handlePlainTextAction(true))

  // Tab 3: Settings
  $('set-upload-mode').addEventListener('change', (e) => {
    void persistSettings({ uploadMode: (e.target as HTMLSelectElement).value as UploadMode })
  })
  $('set-auto-long').addEventListener('change', (e) => {
    void persistSettings({ autoInterceptLongText: (e.target as HTMLInputElement).checked })
  })
  let thresholdTimer: ReturnType<typeof setTimeout> | null = null
  const saveThresholdNow = () => {
    if (thresholdTimer !== null) {
      clearTimeout(thresholdTimer)
      thresholdTimer = null
    }
    const val = Number($<HTMLInputElement>('set-threshold').value)
    if (Number.isFinite(val) && val >= 200) {
      void persistSettings({ longTextThreshold: val })
    }
  }
  $('set-threshold').addEventListener('change', saveThresholdNow)
  $('set-threshold').addEventListener('input', () => {
    if (thresholdTimer !== null) clearTimeout(thresholdTimer)
    thresholdTimer = setTimeout(saveThresholdNow, 250)
  })
  $('set-auto-bc').addEventListener('change', (e) => {
    void persistSettings({ autoInterceptBlockClip: (e.target as HTMLInputElement).checked })
  })
  $('set-smart-name').addEventListener('change', (e) => {
    void persistSettings({ smartFileName: (e.target as HTMLInputElement).checked })
  })
  $('set-exclude-sensitive').addEventListener('change', (e) => {
    void persistSettings({ excludeSensitiveByDefault: (e.target as HTMLInputElement).checked })
  })
  $('set-skip-binary').addEventListener('change', (e) => {
    void persistSettings({ skipBinaryPlaceholders: (e.target as HTMLInputElement).checked })
  })
  $('text-ext-select').addEventListener('change', (e) => {
    void persistSettings({ defaultTextExt: (e.target as HTMLSelectElement).value })
  })
}

async function hydratePersistedBackgroundError(): Promise<void> {
  if (isDemoMode) return
  let lastErr: PersistedBgError | undefined
  try {
    lastErr = await sessionStorageGet<PersistedBgError>(LAST_BG_ERROR_SESSION_KEY)
  } catch {}
  if (!lastErr) {
    try {
      const res = await sendRuntimeMessage<{ ok?: boolean; error?: PersistedBgError | null }>({
        type: 'bg:getLastError'
      })
      if (res?.error?.message) lastErr = res.error
    } catch {}
  }
  if (lastErr?.message) {
    setStatus(`⚠️ 上次后台操作失败：${lastErr.message}`, 'error')
    await sessionStorageRemove(LAST_BG_ERROR_SESSION_KEY)
    void sendRuntimeMessage({ type: 'bg:clearLastError', tabId: lastErr.tabId }).catch(() => {})
  }
}

async function boot(): Promise<void> {
  bindEvents()
  await syncSettingsToUi()
  if (isDemoMode) {
    mergeIntoWorkbench(DEMO_ITEMS)
    setStatus('演示模式：全媒体工作台就绪（含代码 + PNG + PDF + 敏感文件）', 'idle')
  } else {
    renderFileList()
    await hydratePersistedBackgroundError()
  }
  updateTextStats()
}

void boot()
