import { resolveSiteAdapter } from '../content/adapters/registry'
import type { ActiveTabStatus } from '../shared/messages'

export interface TabLike {
  id?: number
  windowId?: number
  url?: string
  pendingUrl?: string
  title?: string
}

const EXTENSION_STORE_PREFIXES = [
  'https://chrome.google.com/webstore',
  'https://chromewebstore.google.com',
  'https://microsoftedge.microsoft.com/addons',
  'https://addons.mozilla.org'
]

const RESTRICTED_SCHEME_PREFIXES = [
  'chrome://',
  'edge://',
  'about:',
  'chrome-extension://',
  'moz-extension://',
  'devtools://',
  'view-source:'
]

export function isExtensionStoreUrl(url?: string): boolean {
  if (!url) return false
  const lower = url.trim().toLowerCase()
  return EXTENSION_STORE_PREFIXES.some((prefix) => lower.startsWith(prefix))
}

export function describeRestrictedPage(url?: string): string | null {
  if (!url) return null
  const lower = url.trim().toLowerCase()
  if (RESTRICTED_SCHEME_PREFIXES.some((prefix) => lower.startsWith(prefix))) {
    return '当前标签页为浏览器内置受保护页面，无法注入文件；请先切换到 AI 对话网页后再重试'
  }
  if (isExtensionStoreUrl(lower)) {
    return '浏览器限制扩展向扩展商店页面注入内容；请切换到 AI 对话网页后再重试'
  }
  return null
}

function resolveTabUrl(tab: TabLike): string {
  const primaryUrl = typeof tab.url === 'string' ? tab.url.trim() : ''
  const pendingUrl = typeof tab.pendingUrl === 'string' ? tab.pendingUrl.trim() : ''
  if (primaryUrl && primaryUrl.toLowerCase() !== 'about:blank') {
    return primaryUrl
  }
  return pendingUrl || primaryUrl
}

export function classifyActiveTab(tab: TabLike | null | undefined): ActiveTabStatus {
  const windowField = typeof tab?.windowId === 'number' && tab.windowId >= 0 ? { windowId: tab.windowId } : {}

  if (!tab || typeof tab.id !== 'number') {
    return {
      state: 'idle',
      label: '未检测到活动标签页',
      detail: '请先点击选中一个网页标签页',
      ...windowField
    }
  }

  const rawUrl = resolveTabUrl(tab)
  if (!rawUrl) {
    return {
      state: 'restricted',
      label: '受限页面 · 无法注入',
      detail: '当前标签页为浏览器受保护页面或未授予站点访问权限，无法注入文件；请切换到 AI 对话网页后再试',
      tabId: tab.id,
      ...windowField
    }
  }

  const restrictedReason = describeRestrictedPage(rawUrl)
  if (restrictedReason) {
    return {
      state: 'restricted',
      label: isExtensionStoreUrl(rawUrl) ? '扩展商店 · 无法注入' : '受限页面 · 无法注入',
      detail: restrictedReason,
      tabId: tab.id,
      ...windowField
    }
  }

  let parsed: URL
  try {
    parsed = new URL(rawUrl)
  } catch {
    return {
      state: 'restricted',
      label: '受限页面 · 无法注入',
      detail: '当前页面地址不可访问，无法注入文件；请切换到 AI 对话网页后再试',
      tabId: tab.id,
      ...windowField
    }
  }

  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    return {
      state: 'restricted',
      label: '受限页面 · 无法注入',
      detail: '当前页面非 HTTP(S) 网页，浏览器限制扩展注入文件；请切换到 AI 对话网页后再试',
      tabId: tab.id,
      ...windowField
    }
  }

  const hostname = parsed.hostname.toLowerCase()
  const adapter = resolveSiteAdapter(hostname)
  if (adapter.id !== 'generic') {
    return {
      state: 'ready',
      label: `${adapter.displayName} · 就绪`,
      detail: `已识别 ${adapter.displayName}（${hostname}），可直接还原并注入附件`,
      siteId: adapter.id,
      tabId: tab.id,
      ...windowField
    }
  }

  return {
    state: 'warning',
    label: '通用网页 · 兼容模式',
    detail: `当前页面（${hostname}）非内置 AI 对话站点，注入时将尝试通用兼容模式`,
    siteId: 'generic',
    tabId: tab.id,
    ...windowField
  }
}

export interface ActiveTabBroadcastPayload {
  status: ActiveTabStatus
  windowId?: number
}

const GLOBAL_WINDOW_KEY = -1

export class ActiveTabStatusCoordinator {
  private nextSeq = 0
  private readonly latestSeqByWindow = new Map<number, number>()
  private readonly onBroadcast: (payload: ActiveTabBroadcastPayload) => void

  constructor(onBroadcast: (payload: ActiveTabBroadcastPayload) => void) {
    this.onBroadcast = onBroadcast
  }

  private normalizeWindowKey(windowId?: number): number {
    return typeof windowId === 'number' && windowId >= 0 ? windowId : GLOBAL_WINDOW_KEY
  }

  private beginUpdate(windowId?: number): { windowKey: number; seq: number } {
    const windowKey = this.normalizeWindowKey(windowId)
    const seq = ++this.nextSeq
    this.latestSeqByWindow.set(windowKey, seq)
    return { windowKey, seq }
  }

  publishSync(tab: TabLike | null | undefined, windowId?: number): boolean {
    const resolvedWindowId =
      typeof windowId === 'number' && windowId >= 0
        ? windowId
        : typeof tab?.windowId === 'number' && tab.windowId >= 0
          ? tab.windowId
          : undefined
    const ticket = this.beginUpdate(resolvedWindowId)
    return this.commit(ticket, tab, resolvedWindowId)
  }

  async publishAsync(
    windowId: number | undefined,
    resolveTab: () => Promise<TabLike | null | undefined>
  ): Promise<boolean> {
    const ticket = this.beginUpdate(windowId)
    const tab = await resolveTab()
    const resolvedWindowId =
      typeof tab?.windowId === 'number' && tab.windowId >= 0
        ? tab.windowId
        : typeof windowId === 'number' && windowId >= 0
          ? windowId
          : undefined
    return this.commit(ticket, tab, resolvedWindowId)
  }

  clearWindow(windowId: number): void {
    if (typeof windowId === 'number' && windowId >= 0) {
      this.latestSeqByWindow.delete(windowId)
    }
  }

  private commit(
    ticket: { windowKey: number; seq: number },
    tab: TabLike | null | undefined,
    resolvedWindowId: number | undefined
  ): boolean {
    if (this.latestSeqByWindow.get(ticket.windowKey) !== ticket.seq) {
      return false
    }
    if (resolvedWindowId !== undefined && resolvedWindowId !== ticket.windowKey) {
      const latestForResolved = this.latestSeqByWindow.get(resolvedWindowId) ?? 0
      if (latestForResolved > ticket.seq) {
        return false
      }
      this.latestSeqByWindow.set(resolvedWindowId, ticket.seq)
    }

    const normalizedTab =
      tab && resolvedWindowId !== undefined && tab.windowId === undefined ? { ...tab, windowId: resolvedWindowId } : tab
    const status = classifyActiveTab(normalizedTab)
    this.onBroadcast({
      status,
      ...(resolvedWindowId !== undefined ? { windowId: resolvedWindowId } : {})
    })
    return true
  }
}
