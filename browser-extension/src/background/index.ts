import { bytesToBase64 } from '../../../protocol/ts/archiveEnvelope'
import { makeTextFileName } from '../../../protocol/ts/fileNaming'
import { splitPlainTextAttachment } from '../shared/archiveRestore'
import {
  extApi,
  getTabById,
  isFirefoxRuntime,
  queryActiveTab,
  queryAllHttpTabs,
  sendTabMessage
} from '../shared/browserApi'
import type { BgRequest, ContentInjectResponse, SerializedInjectFile } from '../shared/messages'
import { type ExtensionSettings, loadSettings, saveSettings } from '../shared/settings'

function describeRestrictedPage(url?: string): string | null {
  if (!url) return null
  const lower = url.toLowerCase()
  if (
    lower.startsWith('chrome://') ||
    lower.startsWith('edge://') ||
    lower.startsWith('about:') ||
    lower.startsWith('chrome-extension://') ||
    lower.startsWith('moz-extension://') ||
    lower.startsWith('devtools://') ||
    lower.startsWith('view-source:')
  ) {
    return '当前标签页为浏览器内置受保护页面，无法注入文件；请先切换到 AI 对话网页后再重试'
  }
  if (
    lower.startsWith('https://chrome.google.com/webstore') ||
    lower.startsWith('https://chromewebstore.google.com') ||
    lower.startsWith('https://microsoftedge.microsoft.com/addons') ||
    lower.startsWith('https://addons.mozilla.org')
  ) {
    return '浏览器限制扩展向扩展商店页面注入内容；请切换到 AI 对话网页后再重试'
  }
  return null
}

async function ensureContentScriptOnTab(tabId: number, tabUrl?: string): Promise<void> {
  try {
    const pong = await sendTabMessage<{ ok?: boolean }>(tabId, { type: 'cs:ping' })
    if (pong?.ok) return
  } catch {
    // Dynamically inject when page predates extension reload or is a generic AI site
  }

  const url = tabUrl ?? (await getTabById(tabId))?.url
  const restricted = describeRestrictedPage(url)
  if (restricted) {
    throw new Error(restricted)
  }

  if (!extApi.scripting?.executeScript) {
    throw new Error('当前浏览器环境不支持动态注入脚本，请刷新目标 AI 网页后重试')
  }

  try {
    await extApi.scripting.executeScript({
      target: { tabId },
      files: ['content.js']
    })
  } catch (err) {
    const raw = err instanceof Error ? err.message : String(err)
    if (/cannot access|missing host permission|permission/i.test(raw)) {
      throw new Error(`无法访问当前页面（请在浏览器扩展详情页授予站点访问权限，或刷新网页后重试）。原始信息：${raw}`)
    }
    throw new Error(`无法注入页面脚本：${raw}`)
  }

  for (let attempt = 0; attempt < 4; attempt++) {
    try {
      const pong = await sendTabMessage<{ ok?: boolean }>(tabId, { type: 'cs:ping' })
      if (pong?.ok) return
    } catch {
      await new Promise((r) => setTimeout(r, 50))
    }
  }
}

async function resolveTargetTab(explicitTabId?: number): Promise<{ id: number; url?: string }> {
  if (typeof explicitTabId === 'number' && explicitTabId >= 0) {
    const tab = await getTabById(explicitTabId)
    return { id: explicitTabId, url: tab?.url }
  }
  const tab = await queryActiveTab()
  if (tab && typeof tab.id === 'number') return { id: tab.id, url: tab.url }
  throw new Error('未找到当前活动标签页，请先点击选中 AI 对话标签页')
}

async function broadcastSettingsToTabs(settings: ExtensionSettings): Promise<void> {
  const tabs = await queryAllHttpTabs()
  await Promise.allSettled(
    tabs
      .filter((t) => typeof t.id === 'number')
      .map((t) => sendTabMessage(t.id as number, { type: 'cs:settingsUpdated', settings }))
  )
}

async function injectFilesIntoTab(
  tabId: number,
  files: SerializedInjectFile[],
  sourceLabel = 'ClipRelay',
  tabUrl?: string
): Promise<ContentInjectResponse> {
  await ensureContentScriptOnTab(tabId, tabUrl)
  return sendTabMessage<ContentInjectResponse>(tabId, {
    type: 'cs:injectFiles',
    files,
    sourceLabel
  })
}

async function handleBgRequest(msg: BgRequest): Promise<any> {
  switch (msg.type) {
    case 'bg:injectFiles': {
      try {
        const target = await resolveTargetTab(msg.tabId)
        const res = await injectFilesIntoTab(target.id, msg.files, msg.sourceLabel || 'ClipRelay', target.url)
        return {
          ok: res.ok,
          injectedCount: res.injectedCount ?? msg.files.length,
          failedCount: res.failedCount,
          strategy: res.strategy,
          siteId: res.siteId,
          error: res.error
        }
      } catch (err) {
        return { ok: false, error: err instanceof Error ? err.message : String(err) }
      }
    }

    case 'bg:injectFileChunk': {
      try {
        const target = await resolveTargetTab(msg.tabId)
        await ensureContentScriptOnTab(target.id, target.url)
        const { tabId: _tabId, type: _type, ...chunkPayload } = msg
        return await sendTabMessage<ContentInjectResponse>(target.id, {
          type: 'cs:injectFileChunk',
          ...chunkPayload
        })
      } catch (err) {
        return { ok: false, error: err instanceof Error ? err.message : String(err) }
      }
    }

    case 'bg:injectTextAsFile': {
      try {
        const target = await resolveTargetTab(msg.tabId)
        const settings = await loadSettings()
        const { fileName } = makeTextFileName(
          msg.text,
          msg.fileName || '',
          msg.ext || settings.defaultTextExt,
          settings.smartFileName
        )
        const maxAttachmentBytes = settings.maxAttachmentSizeMb > 0 ? settings.maxAttachmentSizeMb * 1024 * 1024 : 0
        const attachments = splitPlainTextAttachment(msg.text, fileName, maxAttachmentBytes)
        const totalBytes = attachments.reduce((sum, a) => sum + a.bytes.byteLength, 0)
        const res = await injectFilesIntoTab(
          target.id,
          attachments.map((att) => ({
            fileName: att.fileName,
            mimeType: att.mimeType,
            dataBase64: bytesToBase64(att.bytes)
          })),
          attachments.length > 1 ? `Text (${attachments.length} parts)` : 'Text',
          target.url
        )
        return {
          ok: res.ok,
          fileName: attachments.length > 1 ? `${fileName} (${attachments.length} 份拆分)` : fileName,
          byteLength: totalBytes,
          injectedCount: res.injectedCount ?? attachments.length,
          strategy: res.strategy,
          siteId: res.siteId,
          error: res.error
        }
      } catch (err) {
        return { ok: false, error: err instanceof Error ? err.message : String(err) }
      }
    }

    case 'bg:getSettings':
      return { ok: true, settings: await loadSettings() }

    case 'bg:saveSettings': {
      const updated = await saveSettings(msg.patch)
      void broadcastSettingsToTabs(updated)
      return { ok: true, settings: updated }
    }

    case 'bg:broadcastSettings': {
      void broadcastSettingsToTabs(msg.settings)
      return { ok: true }
    }

    case 'bg:getActiveTabInfo': {
      const tab = await queryActiveTab()
      return { ok: true, tab }
    }

    default:
      return { ok: false, error: 'Unknown background message' }
  }
}

// Chromium Side Panel auto-open on action click
if (extApi.sidePanel?.setPanelBehavior) {
  try {
    extApi.sidePanel.setPanelBehavior({ openPanelOnActionClick: true }).catch(() => {})
  } catch {}
}

// Firefox Sidebar toggle on toolbar click
if (isFirefoxRuntime() && extApi.action?.onClicked) {
  extApi.action.onClicked.addListener(() => {
    try {
      extApi.sidebarAction?.toggle?.()
    } catch {}
  })
}

// Context menus (compatible with both Chrome callback API and Firefox Promise API)
function createContextMenus(): void {
  const defs = [
    {
      id: 'cliprelay-inject-default',
      title: 'ClipRelay: 剪贴板一键还原并注入（默认模式）',
      contexts: ['editable', 'page']
    },
    {
      id: 'cliprelay-inject-zip',
      title: 'ClipRelay: 还原为 📦 完整目录树 ZIP 注入',
      contexts: ['editable', 'page']
    },
    {
      id: 'cliprelay-inject-hybrid',
      title: 'ClipRelay: 还原为 📄 代码 .md + 🖼 媒体独立附件注入',
      contexts: ['editable', 'page']
    }
  ]
  for (const def of defs) {
    try {
      extApi.contextMenus?.create?.(def)
    } catch {}
  }
}

extApi.runtime?.onInstalled?.addListener(() => {
  try {
    const removeAll = extApi.contextMenus?.removeAll
    if (!removeAll) {
      createContextMenus()
      return
    }
    if (isFirefoxRuntime()) {
      Promise.resolve(removeAll.call(extApi.contextMenus))
        .catch(() => {})
        .finally(() => createContextMenus())
      return
    }
    removeAll.call(extApi.contextMenus, () => createContextMenus())
  } catch {}
})

function flashActionErrorBadge(tabId: number, err: unknown): void {
  const detail = err instanceof Error ? err.message : String(err)
  console.warn('[ClipRelay]', detail)
  try {
    extApi.action?.setBadgeBackgroundColor?.({ tabId, color: '#D70015' })
    extApi.action?.setBadgeText?.({ tabId, text: '!' })
    extApi.action?.setTitle?.({ tabId, title: `ClipRelay: ${detail}` })
    setTimeout(() => {
      try {
        extApi.action?.setBadgeText?.({ tabId, text: '' })
        extApi.action?.setTitle?.({ tabId, title: 'ClipRelay' })
      } catch {}
    }, 3500)
  } catch {}
}

extApi.contextMenus?.onClicked?.addListener(async (info: any, tab: any) => {
  const tabId = tab?.id
  if (typeof tabId !== 'number') return
  try {
    await ensureContentScriptOnTab(tabId, tab?.url)
    if (info.menuItemId === 'cliprelay-inject-default') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile' })
    } else if (info.menuItemId === 'cliprelay-inject-zip') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile', restoreMode: 'zip' })
    } else if (info.menuItemId === 'cliprelay-inject-hybrid') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile', restoreMode: 'hybrid_md' })
    }
  } catch (err) {
    flashActionErrorBadge(tabId, err)
  }
})

// Keyboard shortcuts
extApi.commands?.onCommand?.addListener(async (command: string) => {
  const tab = await queryActiveTab()
  const tabId = tab?.id
  if (typeof tabId !== 'number') return
  try {
    await ensureContentScriptOnTab(tabId, tab?.url)
    if (command === 'quick-inject-default') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile' })
    } else if (command === 'quick-inject-zip') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile', restoreMode: 'zip' })
    }
  } catch (err) {
    flashActionErrorBadge(tabId, err)
  }
})

extApi.runtime?.onMessage?.addListener((msg: BgRequest, _sender: any, sendResponse: (res: any) => void) => {
  if (!msg || typeof msg.type !== 'string' || !msg.type.startsWith('bg:')) return false
  const promise = handleBgRequest(msg)
  if (isFirefoxRuntime()) {
    return promise
  }
  void promise.then(sendResponse, (err) => {
    sendResponse({ ok: false, error: err instanceof Error ? err.message : String(err) })
  })
  return true
})
