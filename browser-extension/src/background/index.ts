import { bytesToBase64 } from '../../../protocol/ts/archiveEnvelope'
import { getMimeType, makeTextFileName } from '../../../protocol/ts/fileNaming'
import { extApi, isFirefoxRuntime, queryActiveTab, sendTabMessage } from '../shared/browserApi'
import type { BgRequest, ContentInjectResponse, SerializedInjectFile } from '../shared/messages'
import { loadSettings, saveSettings } from '../shared/settings'

async function ensureContentScriptOnTab(tabId: number): Promise<void> {
  try {
    const pong = await sendTabMessage<{ ok?: boolean }>(tabId, { type: 'cs:ping' })
    if (pong?.ok) return
  } catch {
    // Dynamically inject for generic fallback pages
  }
  if (extApi.scripting?.executeScript) {
    await extApi.scripting.executeScript({
      target: { tabId },
      files: ['content.js']
    })
  }
}

async function resolveTargetTabId(explicitTabId?: number): Promise<number> {
  if (typeof explicitTabId === 'number' && explicitTabId >= 0) return explicitTabId
  const tab = await queryActiveTab()
  if (tab && typeof tab.id === 'number') return tab.id
  throw new Error('未找到当前活动标签页')
}

async function injectFilesIntoTab(
  tabId: number,
  files: SerializedInjectFile[],
  sourceLabel = 'ClipRelay'
): Promise<ContentInjectResponse> {
  await ensureContentScriptOnTab(tabId)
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
        const tabId = await resolveTargetTabId(msg.tabId)
        const res = await injectFilesIntoTab(tabId, msg.files, msg.sourceLabel || 'ClipRelay')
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
        const tabId = await resolveTargetTabId(msg.tabId)
        await ensureContentScriptOnTab(tabId)
        const { tabId: _tabId, type: _type, ...chunkPayload } = msg
        return await sendTabMessage<ContentInjectResponse>(tabId, {
          type: 'cs:injectFileChunk',
          ...chunkPayload
        })
      } catch (err) {
        return { ok: false, error: err instanceof Error ? err.message : String(err) }
      }
    }

    case 'bg:injectTextAsFile': {
      try {
        const tabId = await resolveTargetTabId(msg.tabId)
        const settings = await loadSettings()
        const { fileName } = makeTextFileName(
          msg.text,
          msg.fileName || '',
          msg.ext || settings.defaultTextExt,
          settings.smartFileName
        )
        const bytes = new TextEncoder().encode(msg.text)
        const res = await injectFilesIntoTab(
          tabId,
          [
            {
              fileName,
              mimeType: getMimeType(fileName),
              dataBase64: bytesToBase64(bytes)
            }
          ],
          'Text'
        )
        return {
          ok: res.ok,
          fileName,
          byteLength: bytes.byteLength,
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

    case 'bg:saveSettings':
      return { ok: true, settings: await saveSettings(msg.patch) }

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

extApi.contextMenus?.onClicked?.addListener(async (info: any, tab: any) => {
  const tabId = tab?.id
  if (typeof tabId !== 'number') return
  try {
    await ensureContentScriptOnTab(tabId)
    if (info.menuItemId === 'cliprelay-inject-default') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile' })
    } else if (info.menuItemId === 'cliprelay-inject-zip') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile', restoreMode: 'zip' })
    } else if (info.menuItemId === 'cliprelay-inject-hybrid') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile', restoreMode: 'hybrid_md' })
    }
  } catch {}
})

// Keyboard shortcuts
extApi.commands?.onCommand?.addListener(async (command: string) => {
  const tab = await queryActiveTab()
  const tabId = tab?.id
  if (typeof tabId !== 'number') return
  try {
    await ensureContentScriptOnTab(tabId)
    if (command === 'quick-inject-default') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile' })
    } else if (command === 'quick-inject-zip') {
      await sendTabMessage(tabId, { type: 'cs:triggerClipboardAsFile', restoreMode: 'zip' })
    }
  } catch {}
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
