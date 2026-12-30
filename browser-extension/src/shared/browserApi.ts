export interface ExtensionPortLike {
  postMessage: (msg: unknown) => void
  disconnect?: () => void
  onMessage: { addListener: (cb: (msg: unknown) => void) => void }
  onDisconnect: { addListener: (cb: () => void) => void }
}

export interface StorageChangeLike {
  newValue?: unknown
  oldValue?: unknown
}

export interface ExtensionTabLike {
  id?: number
  url?: string
  title?: string
}

export interface ExtensionApi {
  runtime?: {
    id?: string
    lastError?: { message?: string }
    sendMessage?: (message: unknown, callback?: () => void) => Promise<unknown> | undefined
    connectNative?: (hostName: string) => ExtensionPortLike
    onInstalled?: { addListener: (cb: () => void) => void }
    onMessage?: {
      addListener: <M = never>(
        cb: (msg: M, sender: { tab?: ExtensionTabLike } | undefined, sendResponse: (res: unknown) => void) => unknown
      ) => void
    }
  }
  storage?: {
    local?: {
      get?: (key: string) => Promise<Record<string, unknown> | undefined>
      set?: (items: Record<string, unknown>) => Promise<void>
    }
    onChanged?: {
      addListener?: (cb: (changes: Record<string, StorageChangeLike>, areaName?: string) => void) => void
    }
  }
  tabs?: {
    query?: (queryInfo: Record<string, unknown>) => Promise<ExtensionTabLike[] | undefined>
    get?: (tabId: number) => Promise<ExtensionTabLike | null | undefined>
    sendMessage?: (tabId: number, message: unknown) => Promise<unknown>
  }
  scripting?: {
    executeScript?: (injection: { target: { tabId: number }; files: string[] }) => Promise<unknown>
  }
  sidePanel?: {
    setPanelBehavior?: (options: { openPanelOnActionClick: boolean }) => Promise<void>
  }
  sidebarAction?: {
    toggle?: () => void
  }
  action?: {
    onClicked?: { addListener: (cb: () => void) => void }
    setBadgeBackgroundColor?: (details: { tabId: number; color: string }) => void
    setBadgeText?: (details: { tabId: number; text: string }) => void
    setTitle?: (details: { tabId: number; title: string }) => void
  }
  contextMenus?: {
    create?: (def: Record<string, unknown>) => void
    removeAll?: () => Promise<void> | undefined
    onClicked?: {
      addListener: (cb: (info: { menuItemId?: string | number }, tab?: ExtensionTabLike) => void) => void
    }
  }
  commands?: {
    onCommand?: { addListener: (cb: (command: string) => void) => void }
  }
}

interface ExtensionGlobalThis {
  browser?: ExtensionApi
  chrome?: ExtensionApi
}

function getRawBrowser(): ExtensionApi | undefined {
  return (globalThis as ExtensionGlobalThis).browser
}

function getRawChrome(): ExtensionApi | undefined {
  return (globalThis as ExtensionGlobalThis).chrome
}

function getExtApi(): ExtensionApi | undefined {
  return getRawBrowser() ?? getRawChrome()
}

function toError(err: unknown): Error {
  return err instanceof Error ? err : new Error(String(err))
}

export const extApi: ExtensionApi = getExtApi() ?? {}

export const isFirefoxRuntime = (): boolean =>
  typeof getRawBrowser()?.runtime?.sendMessage === 'function' && typeof getRawBrowser()?.sidebarAction !== 'undefined'

export async function storageGet<T>(key: string): Promise<T | undefined> {
  const area = getExtApi()?.storage?.local
  if (!area || typeof area.get !== 'function') return undefined
  try {
    const items = (await area.get(key)) as Record<string, unknown> | undefined
    return items?.[key] as T | undefined
  } catch {
    return undefined
  }
}

export async function storageSet(key: string, value: unknown): Promise<void> {
  const area = getExtApi()?.storage?.local
  if (!area || typeof area.set !== 'function') {
    throw new Error('Extension storage.local API is unavailable')
  }
  try {
    await area.set({ [key]: value })
  } catch (err) {
    throw toError(err)
  }
}

export async function queryActiveTab(): Promise<{ id?: number; url?: string; title?: string } | null> {
  try {
    const tabs = await getExtApi()?.tabs?.query?.({ active: true, currentWindow: true })
    return tabs?.[0] ?? null
  } catch {
    return null
  }
}

export async function queryAllHttpTabs(): Promise<Array<{ id?: number; url?: string }>> {
  try {
    const tabs = await getExtApi()?.tabs?.query?.({ url: ['http://*/*', 'https://*/*'] })
    return tabs ?? []
  } catch {
    return []
  }
}

export async function getTabById(tabId: number): Promise<{ id?: number; url?: string; title?: string } | null> {
  try {
    return (await getExtApi()?.tabs?.get?.(tabId)) ?? null
  } catch {
    return null
  }
}

export async function sendTabMessage<T = unknown>(tabId: number, message: unknown): Promise<T> {
  const tabs = getExtApi()?.tabs
  if (!tabs || typeof tabs.sendMessage !== 'function') {
    throw new Error('Extension tabs.sendMessage API is unavailable')
  }
  try {
    return (await tabs.sendMessage(tabId, message)) as T
  } catch (err) {
    throw toError(err)
  }
}

export async function sendRuntimeMessage<T = unknown>(message: unknown): Promise<T> {
  const runtime = getExtApi()?.runtime
  if (!runtime || typeof runtime.sendMessage !== 'function') {
    throw new Error('Extension runtime.sendMessage API is unavailable')
  }
  try {
    return (await runtime.sendMessage(message)) as T
  } catch (err) {
    throw toError(err)
  }
}
