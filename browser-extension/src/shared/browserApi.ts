function getRawBrowser(): any {
  return (globalThis as any).browser
}

function getRawChrome(): any {
  return (globalThis as any).chrome
}

const hasPromiseBrowserApi = typeof getRawBrowser()?.runtime?.sendMessage === 'function'

export const extApi: any = hasPromiseBrowserApi ? getRawBrowser() : getRawChrome()

export const isFirefoxRuntime = (): boolean =>
  typeof getRawBrowser()?.runtime?.sendMessage === 'function' && typeof getRawBrowser()?.sidebarAction !== 'undefined'

function getStorageLocal(): { area: any; isPromiseApi: boolean } {
  const b = getRawBrowser()
  if (typeof b?.storage?.local?.get === 'function' && typeof b?.runtime?.sendMessage === 'function') {
    return { area: b.storage.local, isPromiseApi: true }
  }
  const c = getRawChrome()
  if (typeof c?.storage?.local?.get === 'function') {
    return { area: c.storage.local, isPromiseApi: false }
  }
  return { area: extApi?.storage?.local, isPromiseApi: hasPromiseBrowserApi }
}

export async function storageGet<T>(key: string): Promise<T | undefined> {
  const { area, isPromiseApi } = getStorageLocal()
  if (!area || typeof area.get !== 'function') return undefined
  return await new Promise<T | undefined>((resolve) => {
    try {
      let settled = false
      const done = (items: Record<string, unknown> | undefined) => {
        if (settled) return
        settled = true
        resolve(items?.[key] as T | undefined)
      }
      if (isPromiseApi) {
        Promise.resolve(area.get(key))
          .then((items) => done(items))
          .catch(() => done(undefined))
        return
      }
      const maybePromise = area.get(key, (items: Record<string, unknown>) => {
        if (getRawChrome()?.runtime?.lastError) {
          done(undefined)
        } else {
          done(items)
        }
      })
      if (maybePromise && typeof maybePromise.then === 'function') {
        maybePromise.then((items: Record<string, unknown>) => done(items)).catch(() => done(undefined))
      }
    } catch {
      resolve(undefined)
    }
  })
}

export async function storageSet(key: string, value: unknown): Promise<void> {
  const { area, isPromiseApi } = getStorageLocal()
  if (!area || typeof area.set !== 'function') {
    throw new Error('Extension storage.local API is unavailable')
  }
  await new Promise<void>((resolve, reject) => {
    let settled = false
    const ok = () => {
      if (settled) return
      settled = true
      resolve()
    }
    const fail = (err: unknown) => {
      if (settled) return
      settled = true
      reject(err instanceof Error ? err : new Error(String(err)))
    }
    try {
      if (isPromiseApi) {
        Promise.resolve(area.set({ [key]: value })).then(ok, fail)
        return
      }
      const maybePromise = area.set({ [key]: value }, () => {
        const lastErr = getRawChrome()?.runtime?.lastError
        if (lastErr) fail(lastErr.message || String(lastErr))
        else ok()
      })
      if (maybePromise && typeof maybePromise.then === 'function') {
        maybePromise.then(ok, fail)
      }
    } catch (err) {
      fail(err)
    }
  })
}

function getStorageSession(): { area: any; isPromiseApi: boolean } {
  const b = getRawBrowser()
  if (typeof b?.storage?.session?.get === 'function' && typeof b?.runtime?.sendMessage === 'function') {
    return { area: b.storage.session, isPromiseApi: true }
  }
  const c = getRawChrome()
  if (typeof c?.storage?.session?.get === 'function') {
    return { area: c.storage.session, isPromiseApi: false }
  }
  return { area: extApi?.storage?.session, isPromiseApi: hasPromiseBrowserApi }
}

export async function sessionStorageGet<T>(key: string): Promise<T | undefined> {
  const { area, isPromiseApi } = getStorageSession()
  if (!area || typeof area.get !== 'function') return undefined
  return await new Promise<T | undefined>((resolve) => {
    try {
      let settled = false
      const done = (items: Record<string, unknown> | undefined) => {
        if (settled) return
        settled = true
        resolve(items?.[key] as T | undefined)
      }
      if (isPromiseApi) {
        Promise.resolve(area.get(key))
          .then((items) => done(items))
          .catch(() => done(undefined))
        return
      }
      const maybePromise = area.get(key, (items: Record<string, unknown>) => {
        if (getRawChrome()?.runtime?.lastError) {
          done(undefined)
        } else {
          done(items)
        }
      })
      if (maybePromise && typeof maybePromise.then === 'function') {
        maybePromise.then((items: Record<string, unknown>) => done(items)).catch(() => done(undefined))
      }
    } catch {
      resolve(undefined)
    }
  })
}

export async function sessionStorageSet(key: string, value: unknown): Promise<void> {
  const { area, isPromiseApi } = getStorageSession()
  if (!area || typeof area.set !== 'function') return
  await new Promise<void>((resolve) => {
    let settled = false
    const done = () => {
      if (settled) return
      settled = true
      resolve()
    }
    try {
      if (isPromiseApi) {
        Promise.resolve(area.set({ [key]: value })).then(done, done)
        return
      }
      const maybePromise = area.set({ [key]: value }, done)
      if (maybePromise && typeof maybePromise.then === 'function') {
        maybePromise.then(done, done)
      }
    } catch {
      done()
    }
  })
}

export async function sessionStorageRemove(key: string): Promise<void> {
  const { area, isPromiseApi } = getStorageSession()
  if (!area || typeof area.remove !== 'function') return
  await new Promise<void>((resolve) => {
    let settled = false
    const done = () => {
      if (settled) return
      settled = true
      resolve()
    }
    try {
      if (isPromiseApi) {
        Promise.resolve(area.remove(key)).then(done, done)
        return
      }
      const maybePromise = area.remove(key, done)
      if (maybePromise && typeof maybePromise.then === 'function') {
        maybePromise.then(done, done)
      }
    } catch {
      done()
    }
  })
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

export async function queryAllHttpTabs(): Promise<Array<{ id?: number; url?: string }>> {
  try {
    const filter = { url: ['http://*/*', 'https://*/*'] }
    if (hasPromiseBrowserApi) {
      return (await extApi?.tabs?.query(filter)) ?? []
    }
    return await new Promise((resolve) => {
      extApi?.tabs?.query(filter, (tabs: any[]) => {
        if (getRawChrome()?.runtime?.lastError) resolve([])
        else resolve(tabs ?? [])
      })
    })
  } catch {
    return []
  }
}

export async function getTabById(tabId: number): Promise<{ id?: number; url?: string; title?: string } | null> {
  try {
    if (hasPromiseBrowserApi) {
      return (await extApi?.tabs?.get(tabId)) ?? null
    }
    return await new Promise((resolve) => {
      extApi?.tabs?.get(tabId, (tab: any) => {
        if (getRawChrome()?.runtime?.lastError) resolve(null)
        else resolve(tab ?? null)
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
