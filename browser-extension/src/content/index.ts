import { ArchivePartReassembler, base64ToBytes, probeArchiveEnvelope } from '../../../protocol/ts/archiveEnvelope'
import { estimateBlockClipForChat, mergeParsedFiles, parseBlockClipText } from '../../../protocol/ts/blockclipParser'
import { formatBytes, getMimeType, makeTextFileName, utf8ByteLength } from '../../../protocol/ts/fileNaming'
import { buildRestoreAttachments, restoreZipBytesToAttachments } from '../shared/archiveRestore'
import { extApi } from '../shared/browserApi'
import type { ContentInjectResponse, ContentRequest } from '../shared/messages'
import { loadSettings, type RestoreMode, SETTINGS_STORAGE_KEY, saveSettings } from '../shared/settings'
import { resolveSiteAdapter } from './adapters/registry'
import { deliverFilesToPage, isDispatchingSyntheticEvent } from './delivery'
import { LazyOverlay } from './overlay'

declare global {
  interface Window {
    __clipRelayContentLoaded?: boolean
  }
}

function insertPlainTextIntoEditor(editor: HTMLElement | null, text: string): void {
  if (!editor) return
  editor.focus()
  if (editor instanceof HTMLTextAreaElement || editor instanceof HTMLInputElement) {
    const start = editor.selectionStart ?? editor.value.length
    const end = editor.selectionEnd ?? editor.value.length
    editor.value = `${editor.value.slice(0, start)}${text}${editor.value.slice(end)}`
    editor.selectionStart = editor.selectionEnd = start + text.length
    editor.dispatchEvent(new Event('input', { bubbles: true }))
    return
  }
  try {
    document.execCommand('insertText', false, text)
  } catch {
    editor.textContent = `${editor.textContent || ''}${text}`
    editor.dispatchEvent(new Event('input', { bubbles: true }))
  }
}

function removePastedTextFromEditor(editor: HTMLElement | null, pastedText: string): void {
  if (!editor || !pastedText) return
  const normPasted = pastedText.replace(/\r\n/g, '\n')

  if (editor instanceof HTMLTextAreaElement || editor instanceof HTMLInputElement) {
    const val = editor.value
    let idx = val.lastIndexOf(pastedText)
    let len = pastedText.length
    if (idx < 0 && normPasted !== pastedText) {
      idx = val.lastIndexOf(normPasted)
      len = normPasted.length
    }
    if (idx >= 0) {
      editor.value = `${val.slice(0, idx)}${val.slice(idx + len)}`
      editor.selectionStart = editor.selectionEnd = idx
      editor.dispatchEvent(new Event('input', { bubbles: true }))
    }
    return
  }

  const currentNorm = (editor.innerText || editor.textContent || '').replace(/\r\n/g, '\n').trim()
  if (!currentNorm) return
  editor.focus()

  if (currentNorm === normPasted.trim()) {
    try {
      const sel = window.getSelection()
      if (sel) {
        const range = document.createRange()
        range.selectNodeContents(editor)
        sel.removeAllRanges()
        sel.addRange(range)
        if (document.execCommand('delete')) {
          editor.dispatchEvent(new Event('input', { bubbles: true }))
          return
        }
      }
    } catch {}
    editor.textContent = ''
    editor.dispatchEvent(new Event('input', { bubbles: true }))
    return
  }

  try {
    const beforeLen = currentNorm.length
    if (beforeLen >= normPasted.trim().length && document.execCommand('undo')) {
      const afterNorm = (editor.innerText || editor.textContent || '').replace(/\r\n/g, '\n').trim()
      if (afterNorm.length < beforeLen) {
        editor.dispatchEvent(new Event('input', { bubbles: true }))
      }
    }
  } catch {}
}

export function initContentScript(): void {
  if (window.__clipRelayContentLoaded) return
  window.__clipRelayContentLoaded = true

  const adapter = resolveSiteAdapter(location.hostname)
  const overlay = new LazyOverlay()
  const reassembler = new ArchivePartReassembler()
  let busy = false

  async function rememberStrategy(strategy: 'paste' | 'input' | 'drop'): Promise<void> {
    try {
      const settings = await loadSettings()
      if (settings.lastStrategyBySite[adapter.id] !== strategy) {
        await saveSettings({
          lastStrategyBySite: { ...settings.lastStrategyBySite, [adapter.id]: strategy }
        })
      }
    } catch {}
  }

  async function deliverFilesWithFeedback(files: File[], label: string): Promise<ContentInjectResponse> {
    if (busy) {
      overlay.showToast('正在处理上一批附件，请稍候…', 'info', 1800)
      return { ok: false, error: 'Busy' }
    }
    busy = true
    try {
      const settings = await loadSettings()
      const preferred = settings.lastStrategyBySite[adapter.id]
      const res = await deliverFilesToPage({
        adapter,
        files,
        uploadMode: settings.uploadMode,
        preferredChannel: preferred
      })
      if (res.ok) {
        if (res.strategy) void rememberStrategy(res.strategy)
        const totalSize = files.reduce((sum, f) => sum + f.size, 0)
        const desc = files.length === 1 ? files[0].name : `${files.length} 个附件`
        overlay.showToast(`✅ ${label}: ${desc} (${formatBytes(totalSize)})`, 'success', 3000)
        return {
          ok: true,
          siteId: adapter.id,
          strategy: res.strategy,
          injectedCount: res.injectedCount ?? files.length
        }
      }
      overlay.showToast(`⚠️ ${res.error || '未能挂载附件'}`, 'error', 3600)
      return { ok: false, siteId: adapter.id, error: res.error }
    } finally {
      busy = false
    }
  }

  async function decodeAndDeliverArchiveText(rawText: string, modeOverride?: RestoreMode): Promise<boolean> {
    try {
      const settings = await loadSettings()
      const mode = modeOverride ?? settings.restoreMode
      const progress = await reassembler.pushText(rawText)
      if (!progress.complete || !progress.zipBytes) {
        overlay.showToast(
          `📦 已接收归档分片 ${progress.receivedParts.length}/${progress.total} (${progress.name})，请继续粘贴下一片`,
          'info',
          4200
        )
        return true
      }
      const restored = await restoreZipBytesToAttachments(
        progress.zipBytes,
        progress.name,
        mode,
        settings.excludeSensitiveByDefault
      )
      const files = restored.attachments.map((att) => {
        const buf = att.bytes.buffer.slice(
          att.bytes.byteOffset,
          att.bytes.byteOffset + att.bytes.byteLength
        ) as ArrayBuffer
        return new File([buf], att.fileName, { type: att.mimeType })
      })
      const res = await deliverFilesWithFeedback(files, restored.summary)
      return res.ok
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err)
      overlay.showToast(`❌ 归档解码失败: ${msg}`, 'error', 4000)
      return false
    }
  }

  async function packBlockClipTextAndDeliver(
    rawText: string,
    mode: RestoreMode,
    editorToClean: HTMLElement | null = null
  ): Promise<boolean> {
    const settings = await loadSettings()
    const parsed = parseBlockClipText(rawText)
    let merged = mergeParsedFiles(parsed)
    if (settings.skipBinaryPlaceholders) merged = merged.filter((m) => !m.isBinary)
    if (settings.excludeSensitiveByDefault) merged = merged.filter((m) => !m.isSensitive)
    if (merged.length === 0) {
      overlay.showToast('未解析到可打包的有效代码文件', 'error', 2600)
      return false
    }

    const extracted = merged.map((m) => ({
      relativePath: m.relativePath,
      bytes: new TextEncoder().encode(m.content),
      isBinary: m.isBinary,
      isMedia: m.isBinary,
      isSensitive: m.isSensitive,
      mimeType: 'text/plain',
      language: m.language,
      textContent: m.content
    }))
    const restored = await buildRestoreAttachments(extracted, mode)
    const files = restored.attachments.map((att) => {
      const buf = att.bytes.buffer.slice(
        att.bytes.byteOffset,
        att.bytes.byteOffset + att.bytes.byteLength
      ) as ArrayBuffer
      return new File([buf], att.fileName, { type: att.mimeType })
    })

    if (editorToClean) removePastedTextFromEditor(editorToClean, rawText)
    const res = await deliverFilesWithFeedback(files, restored.summary)
    if (!res.ok && editorToClean) insertPlainTextIntoEditor(editorToClean, rawText)
    return res.ok
  }

  async function deliverPlainTextAsFile(text: string, customName = ''): Promise<boolean> {
    const settings = await loadSettings()
    const { fileName } = makeTextFileName(text, customName, settings.defaultTextExt, settings.smartFileName)
    const file = new File([text], fileName, { type: getMimeType(fileName) })
    const res = await deliverFilesWithFeedback([file], '已转为文件附件')
    return res.ok
  }

  // Cached copy of settings for synchronous paste decisions
  let cachedSettings = {
    autoInterceptLongText: true,
    autoInterceptBlockClip: false,
    longTextThreshold: 4000,
    restoreMode: 'zip' as RestoreMode
  }

  void loadSettings().then((s) => {
    cachedSettings = {
      autoInterceptLongText: s.autoInterceptLongText,
      autoInterceptBlockClip: s.autoInterceptBlockClip,
      longTextThreshold: s.longTextThreshold,
      restoreMode: s.restoreMode
    }
  })

  extApi?.storage?.onChanged?.addListener?.((changes: Record<string, any>) => {
    const next = changes?.[SETTINGS_STORAGE_KEY]?.newValue
    if (next) {
      cachedSettings = {
        autoInterceptLongText: Boolean(next.autoInterceptLongText),
        autoInterceptBlockClip: Boolean(next.autoInterceptBlockClip),
        longTextThreshold: Number(next.longTextThreshold) || 4000,
        restoreMode: next.restoreMode === 'hybrid_md' ? 'hybrid_md' : 'zip'
      }
    }
  })

  // Zero-persistent-DOM smart paste capture listener
  window.addEventListener(
    'paste',
    (e: ClipboardEvent) => {
      if (isDispatchingSyntheticEvent() || busy) return
      const cd = e.clipboardData
      if (!cd) return

      const hasNativeFile = Array.from(cd.items || []).some((it) => it.kind === 'file')
      const text = cd.getData('text/plain') || ''
      if (!text) return
      if (hasNativeFile && text.length < 400) return

      const editor = adapter.findEditor(document)
      if (!editor) return
      const target = e.target as Node | null
      const active = document.activeElement
      const inEditor =
        target === editor ||
        active === editor ||
        (active && editor.contains(active)) ||
        (target && editor.contains(target))
      if (!inEditor) return

      // 1. CR-ARCHIVE-V1 envelope -> ALWAYS intercept & decode into real File attachment(s)!
      const archiveProbe = probeArchiveEnvelope(text)
      if (archiveProbe.match) {
        e.preventDefault()
        e.stopPropagation()
        e.stopImmediatePropagation()
        void decodeAndDeliverArchiveText(text, cachedSettings.restoreMode)
        return
      }

      // 2. Classic BlockClip multi-file markdown
      const bcProbe = estimateBlockClipForChat(text)
      if (bcProbe.match) {
        if (cachedSettings.autoInterceptBlockClip) {
          e.preventDefault()
          e.stopPropagation()
          e.stopImmediatePropagation()
          const mode = cachedSettings.restoreMode
          void packBlockClipTextAndDeliver(text, mode).then((ok) => {
            if (!ok) return
            overlay.showToast(`已自动转为${mode === 'hybrid_md' ? '单文件 MD' : '完整 ZIP'}附件`, 'success', 3600, {
              label: '改贴原文',
              onClick: () => insertPlainTextIntoEditor(editor, text)
            })
          })
        } else {
          const zipBtn = {
            label: '📦 打包 ZIP',
            primary: cachedSettings.restoreMode !== 'hybrid_md',
            onClick: () => void packBlockClipTextAndDeliver(text, 'zip', editor)
          }
          const mdBtn = {
            label: '📄 单文件 MD',
            primary: cachedSettings.restoreMode === 'hybrid_md',
            onClick: () => void packBlockClipTextAndDeliver(text, 'hybrid_md', editor)
          }
          overlay.showActionPill(
            `检测到 BlockClip 代码 (${bcProbe.estimatedFiles} 个文件 · ${formatBytes(utf8ByteLength(text))})`,
            cachedSettings.restoreMode === 'hybrid_md' ? [mdBtn, zipBtn] : [zipBtn, mdBtn]
          )
        }
        return
      }

      // 3. Long plain text -> auto convert to text file
      if (cachedSettings.autoInterceptLongText && text.length >= cachedSettings.longTextThreshold) {
        e.preventDefault()
        e.stopPropagation()
        e.stopImmediatePropagation()
        void deliverPlainTextAsFile(text).then((ok) => {
          if (!ok) return
          overlay.showToast(`已将 ${text.length.toLocaleString()} 字长文本转为附件`, 'success', 3500, {
            label: '改贴原文',
            onClick: () => insertPlainTextIntoEditor(editor, text)
          })
        })
      }
    },
    true
  )

  // Handle commands from Background / Side Panel
  const useFirefoxPromise = typeof (globalThis as any).browser !== 'undefined'
  extApi?.runtime?.onMessage?.addListener?.((msg: ContentRequest, _sender: any, sendResponse: (resp: any) => void) => {
    if (!msg || typeof msg.type !== 'string' || !msg.type.startsWith('cs:')) return false

    if (msg.type === 'cs:ping') {
      const pong = { ok: true, siteId: adapter.id, displayName: adapter.displayName }
      if (useFirefoxPromise) return Promise.resolve(pong)
      sendResponse(pong)
      return false
    }

    if (msg.type === 'cs:injectFiles') {
      const files = msg.files.map((item) => {
        const bytes = base64ToBytes(item.dataBase64)
        const buf = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer
        return new File([buf], item.fileName, { type: item.mimeType || getMimeType(item.fileName) })
      })
      const label = msg.sourceLabel ? `${msg.sourceLabel} 已注入` : '已注入附件'
      const promise = deliverFilesWithFeedback(files, label)
      if (useFirefoxPromise) return promise
      void promise.then(sendResponse)
      return true
    }

    if (msg.type === 'cs:triggerClipboardAsFile') {
      const promise = (async () => {
        try {
          const text = await navigator.clipboard.readText()
          if (!text?.trim()) {
            overlay.showToast('剪贴板为空，未检测到文本', 'info', 2200)
            return { ok: false, error: 'Empty clipboard' }
          }
          if (probeArchiveEnvelope(text).match) {
            const ok = await decodeAndDeliverArchiveText(text, msg.restoreMode)
            return { ok, siteId: adapter.id }
          }
          const parsed = parseBlockClipText(text)
          const ok =
            parsed.length > 0
              ? await packBlockClipTextAndDeliver(text, msg.restoreMode || cachedSettings.restoreMode)
              : await deliverPlainTextAsFile(text, msg.customName || '')
          return { ok, siteId: adapter.id }
        } catch (err) {
          const errMsg = err instanceof Error ? err.message : String(err)
          overlay.showToast('请打开 ClipRelay 侧边栏点「⚡ 读剪贴板一键直注」或在输入框直接 Ctrl+V', 'error', 3600)
          return { ok: false, error: errMsg }
        }
      })()
      if (useFirefoxPromise) return promise
      void promise.then(sendResponse)
      return true
    }

    return false
  })
}

initContentScript()
