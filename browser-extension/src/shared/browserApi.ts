const hasPromiseBrowserApi = typeof (globalThis as any).browser !== 'undefined'

export const extApi: any = hasPromiseBrowserApi ? (globalThis as any).browser : (globalThis as any).chrome

export const isFirefoxRuntime = (): boolean =>
  hasPromiseBrowserApi && typeof (globalThis as any).browser?.sidebarAction !== 'undefined'

export async function storageGet<T>(key: string): Promise<T | undefined> {
  try {
    if (hasPromiseBrowserApi) {
      const items = await extApi?.storage?.local?.get(key)
      return items?.[key] as T | undefined
    }
    return await new Promise<T | undefined>((resolve) => {
      extApi?.storage?.local?.get(key, (items: Record<string, unknown>) => {
        resolve(items?.[key] as T | undefined)
      })
    })
  } catch {
    return undefined
  }
}

export async function storageSet(key: string, value: unknown): Promise<void> {
  try {
    if (hasPromiseBrowserApi) {
      await extApi?.storage?.local?.set({ [key]: value })
      return
    }
    await new Promise<void>((resolve) => {
      extApi?.storage?.local?.set({ [key]: value }, () => resolve())
    })
  } catch {}
}

export async function queryActiveTab(): Promise<{ id?: number; url?: string; title?: string } | null> {
  try {
    if (hasPromiseBrowserApi) {
      const tabs = await extApi?.tabs?.query({ active: true, currentWindow: true })
      return tabs?.[0] ?? null
    }
    return await new Promise((resolve) => {
      extApi?.tabs?.query({ active: true, currentWindow: true }, (tabs: any[]) => {
        resolve(tabs?.[0] ?? null)
      })
    })
  } catch {
    return null
  }
}

export async function sendTabMessage<T = any>(tabId: number, message: unknown): Promise<T> {
  if (hasPromiseBrowserApi) {
    return (await extApi.tabs.sendMessage(tabId, message)) as T
  }
  return await new Promise<T>((resolve, reject) => {
    try {
      extApi.tabs.sendMessage(tabId, message, (response: T) => {
        const lastErr = extApi?.runtime?.lastError
        if (lastErr) reject(new Error(lastErr.message || String(lastErr)))
        else resolve(response)
      })
    } catch (err) {
      reject(err instanceof Error ? err : new Error(String(err)))
    }
  })
}

export async function sendRuntimeMessage<T = any>(message: unknown): Promise<T> {
  if (hasPromiseBrowserApi) {
    return (await extApi.runtime.sendMessage(message)) as T
  }
  return await new Promise<T>((resolve, reject) => {
    try {
      extApi.runtime.sendMessage(message, (response: T) => {
        const lastErr = extApi?.runtime?.lastError
        if (lastErr) reject(new Error(lastErr.message || String(lastErr)))
        else resolve(response)
      })
    } catch (err) {
      reject(err instanceof Error ? err : new Error(String(err)))
    }
  })
}
