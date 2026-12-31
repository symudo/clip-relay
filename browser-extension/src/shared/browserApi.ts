function getRawBrowser(): any {
  return (globalThis as any).browser
}

function getRawChrome(): any {
  return (globalThis as any).chrome
}

export function getExtApi(): any {
  return getRawBrowser() ?? getRawChrome()
}

function toError(err: unknown): Error {
  return err instanceof Error ? err : new Error(String(err))
}

export const extApi: any = getExtApi()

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

export async function queryActiveTab(): Promise<{
  id?: number
  windowId?: number
  url?: string
  pendingUrl?: string
  title?: string
} | null> {
  try {
    const tabs = await getExtApi()?.tabs?.query?.({ active: true, currentWindow: true })
    return tabs?.[0] ?? null
  } catch {
    return null
  }
}

export async function getCurrentWindowId(): Promise<number | undefined> {
  try {
    const win = await getExtApi()?.windows?.getCurrent?.()
    return typeof win?.id === 'number' && win.id >= 0 ? win.id : undefined
  } catch {
    return undefined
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

export async function getTabById(tabId: number): Promise<{
  id?: number
  windowId?: number
  url?: string
  pendingUrl?: string
  title?: string
} | null> {
  try {
    return (await getExtApi()?.tabs?.get?.(tabId)) ?? null
  } catch {
    return null
  }
}

export async function sendTabMessage<T = any>(tabId: number, message: unknown): Promise<T> {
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

export async function sendRuntimeMessage<T = any>(message: unknown): Promise<T> {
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
