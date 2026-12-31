import { resolveSiteAdapter } from '../content/adapters/registry'
import type { ActiveTabStatus } from '../shared/messages'

export interface TabLike {
  id?: number
  url?: string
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

export function classifyActiveTab(tab: TabLike | null | undefined): ActiveTabStatus {
  if (!tab || typeof tab.id !== 'number') {
    return {
      state: 'idle',
      label: '未检测到活动标签页',
      detail: '请先点击选中一个网页标签页'
    }
  }

  const rawUrl = typeof tab.url === 'string' ? tab.url.trim() : ''
  if (!rawUrl) {
    return {
      state: 'restricted',
      label: '受限页面 · 无法注入',
      detail: '当前标签页为浏览器受保护页面或未授予站点访问权限，无法注入文件；请切换到 AI 对话网页后再试',
      tabId: tab.id
    }
  }

  const restrictedReason = describeRestrictedPage(rawUrl)
  if (restrictedReason) {
    return {
      state: 'restricted',
      label: isExtensionStoreUrl(rawUrl) ? '扩展商店 · 无法注入' : '受限页面 · 无法注入',
      detail: restrictedReason,
      tabId: tab.id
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
      tabId: tab.id
    }
  }

  if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
    return {
      state: 'restricted',
      label: '受限页面 · 无法注入',
      detail: '当前页面非 HTTP(S) 网页，浏览器限制扩展注入文件；请切换到 AI 对话网页后再试',
      tabId: tab.id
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
      tabId: tab.id
    }
  }

  return {
    state: 'warning',
    label: '通用网页 · 兼容模式',
    detail: `当前页面（${hostname}）非内置 AI 对话站点，注入时将尝试通用兼容模式`,
    siteId: 'generic',
    tabId: tab.id
  }
}
