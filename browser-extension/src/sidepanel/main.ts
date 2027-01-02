import { extApi, getCurrentWindowId, sendRuntimeMessage } from '../shared/browserApi'
import {
  type BgActiveTabInfoResponse,
  type NativeBridgeStatus,
  type SidepanelEvent,
  shouldApplyActiveTabStatusEvent
} from '../shared/messages'
import { activateTab, setStatus, updateSiteStatusUi } from './dom'
import { createLocalLibraryView } from './localLibraryView'
import { createPasteBoxController, type PasteBoxController } from './pasteBoxController'
import { createSettingsController } from './settingsController'
import { bindThemeEvents, hydrateCachedTheme } from './themeController'
import { createTransferController } from './transferController'
import { DEMO_ITEMS, WorkbenchStore } from './workbenchStore'
import { createWorkbenchView, type WorkbenchView } from './workbenchView'

function bindRuntimeEvents(options: {
  getWindowId: () => number | undefined
  onSiteStatusEvent: () => void
  onPendingArchiveUpdated: (pending: SidepanelEvent extends never ? never : any) => void
  onNativeDbChanged: () => void
}): void {
  extApi?.runtime?.onMessage?.addListener?.((msg: SidepanelEvent) => {
    if (msg?.type === 'sp:pendingArchiveUpdated') {
      options.onPendingArchiveUpdated(msg.pending ?? null)
    } else if (msg?.type === 'sp:nativeDbChanged') {
      options.onNativeDbChanged()
    } else if (msg?.type === 'sp:nativePushResult') {
      setStatus(msg.ok ? `✅ ${msg.summary}` : `❌ ${msg.summary}`)
    } else if (msg?.type === 'sp:activeTabChanged' && msg.status) {
      const eventWindowId = msg.windowId ?? msg.status.windowId
      if (shouldApplyActiveTabStatusEvent(eventWindowId, options.getWindowId())) {
        options.onSiteStatusEvent()
        updateSiteStatusUi(msg.status)
      }
    }
  })
}

function queryInitialSidepanelStatus(options: {
  getWindowId: () => number | undefined
  setWindowId: (id: number) => void
  getSiteStatusRevision: () => number
  onNativeStatus: (status: NativeBridgeStatus) => void
}): void {
  const initialStatusRevision = options.getSiteStatusRevision()
  const windowId = options.getWindowId()
  void sendRuntimeMessage<BgActiveTabInfoResponse>({
    type: 'bg:getActiveTabInfo',
    ...(windowId !== undefined ? { windowId } : {})
  })
    .then((res) => {
      if (options.getWindowId() === undefined) {
        const discovered = res?.tab?.windowId ?? res?.status?.windowId
        if (typeof discovered === 'number' && discovered >= 0) {
          options.setWindowId(discovered)
        }
      }
      if (options.getSiteStatusRevision() === initialStatusRevision && res?.status) {
        updateSiteStatusUi(res.status)
      }
    })
    .catch(() => {
      if (options.getSiteStatusRevision() === initialStatusRevision) {
        updateSiteStatusUi({
          state: 'idle',
          label: '状态检测暂不可用',
          detail: '无法与扩展后台通信，请重新打开侧边栏或刷新扩展'
        })
      }
    })

  // Gently probe Native Messaging host in background so clip-relay-reader.exe lights up green when registered
  void sendRuntimeMessage<{ ok: boolean; status?: NativeBridgeStatus }>({ type: 'bg:nativeStatus' })
    .then((res) => {
      if (res?.status) options.onNativeStatus(res.status)
    })
    .catch(() => {})
}

export async function boot(): Promise<void> {
  const isDemoMode = typeof location !== 'undefined' && new URLSearchParams(location.search).get('demo') === '1'
  let sidepanelWindowId: number | undefined
  let siteStatusRevision = 0

  if (!isDemoMode) {
    sidepanelWindowId = await getCurrentWindowId()
  }

  const store = new WorkbenchStore()
  let workbenchView: WorkbenchView | null = null
  let pasteBoxController: PasteBoxController | null = null

  const settingsController = createSettingsController({
    isDemoMode,
    onWorkbenchSummarySync: () => workbenchView?.syncSummary()
  })

  workbenchView = createWorkbenchView({
    store,
    getSettings: () => settingsController.getSettings(),
    getMaxAttachmentBytes: () => settingsController.getMaxAttachmentBytes()
  })

  const transferController = createTransferController({
    isDemoMode,
    store,
    getSettings: () => settingsController.getSettings(),
    getMaxAttachmentBytes: () => settingsController.getMaxAttachmentBytes(),
    mergeIntoWorkbench: (incoming) => workbenchView!.mergeIntoWorkbench(incoming),
    setManualPasteExpanded: (expanded, focusInput) => pasteBoxController?.setManualPasteExpanded(expanded, focusInput),
    setPasteInputValue: (value) => pasteBoxController?.setPasteInputValue(value),
    updatePlainTextControls: (options) => pasteBoxController?.updatePlainTextControls(options)
  })

  pasteBoxController = createPasteBoxController({
    isDemoMode,
    store,
    getSettings: () => settingsController.getSettings(),
    getMaxAttachmentBytes: () => settingsController.getMaxAttachmentBytes(),
    mergeIntoWorkbench: (incoming) => workbenchView!.mergeIntoWorkbench(incoming),
    importArchiveEnvelope: (rawText) => transferController.importArchiveEnvelope(rawText),
    importBlockClipText: (rawText) => transferController.importBlockClipText(rawText),
    injectAttachmentsIntoActiveTab: (attachments, summary, sourceLabel) =>
      transferController.injectAttachmentsIntoActiveTab(attachments, summary, sourceLabel)
  })

  const localLibraryView = createLocalLibraryView({
    isDemoMode,
    store,
    getSettings: () => settingsController.getSettings(),
    mergeIntoWorkbench: (incoming) => workbenchView!.mergeIntoWorkbench(incoming),
    loadZipBytesIntoWorkbench: (zipBytes, name) => transferController.loadZipBytesIntoWorkbench(zipBytes, name),
    clearRecoveryActions: () => transferController.clearRecoveryActions(),
    showRecoveryActions: (attachments, summary, sourceLabel) =>
      transferController.showRecoveryActions(attachments, summary, sourceLabel)
  })

  document.querySelectorAll<HTMLButtonElement>('.tabs .tab').forEach((btn) => {
    btn.addEventListener('click', () =>
      activateTab(btn.dataset.tab || 'pack', (tabName) => {
        if (tabName === 'library') {
          void localLibraryView.refresh('tab', true)
        }
      })
    )
  })

  bindThemeEvents({
    getThemeMode: () => settingsController.getSettings().themeMode,
    persistThemeMode: (mode, originEl = null) =>
      settingsController.persistSettings({ themeMode: mode }, { animateTheme: true, themeOrigin: originEl })
  })
  settingsController.bindEvents()
  workbenchView.bindEvents()
  pasteBoxController.bindEvents()
  transferController.bindEvents()
  localLibraryView.bindEvents()

  if (!isDemoMode) {
    bindRuntimeEvents({
      getWindowId: () => sidepanelWindowId,
      onSiteStatusEvent: () => {
        siteStatusRevision++
      },
      onPendingArchiveUpdated: (pending) => transferController.updateMultipartBanner(pending),
      onNativeDbChanged: () => localLibraryView.scheduleDbChangedRefresh()
    })
  }

  await settingsController.syncSettingsToUi()

  if (isDemoMode) {
    updateSiteStatusUi({
      state: 'ready',
      label: '演示模式 · 就绪',
      detail: '演示模式：全媒体工作台就绪，不访问浏览器标签页 API'
    })
    workbenchView.mergeIntoWorkbench(DEMO_ITEMS)
    setStatus('演示模式：全媒体工作台就绪（含代码 + PNG + PDF + 敏感文件）')
  } else {
    workbenchView.renderFileList()
    await transferController.syncPendingArchiveFromBackground()
    queryInitialSidepanelStatus({
      getWindowId: () => sidepanelWindowId,
      setWindowId: (id) => {
        sidepanelWindowId = id
      },
      getSiteStatusRevision: () => siteStatusRevision,
      onNativeStatus: (status) => localLibraryView.applyExternalStatus(status)
    })
  }

  pasteBoxController.updatePlainTextControls()
}

if (typeof document !== 'undefined' && typeof location !== 'undefined') {
  hydrateCachedTheme()
  void boot()
}
