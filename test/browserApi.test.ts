import * as assert from 'node:assert/strict'
import { afterEach, describe, it } from 'node:test'
import {
  getTabById,
  isFirefoxRuntime,
  queryActiveTab,
  queryAllHttpTabs,
  sendRuntimeMessage,
  sendTabMessage,
  storageGet,
  storageSet
} from '../browser-extension/src/shared/browserApi'

const prevBrowser = (globalThis as any).browser
const prevChrome = (globalThis as any).chrome

function resetGlobals(): void {
  if (prevBrowser === undefined) {
    delete (globalThis as any).browser
  } else {
    ;(globalThis as any).browser = prevBrowser
  }
  if (prevChrome === undefined) {
    delete (globalThis as any).chrome
  } else {
    ;(globalThis as any).chrome = prevChrome
  }
}

function setRuntimeGlobal(namespace: 'browser' | 'chrome', api: any): void {
  delete (globalThis as any).browser
  delete (globalThis as any).chrome
  ;(globalThis as any)[namespace] = api
}

describe('browserApi MV3 Promise helpers', () => {
  afterEach(() => {
    resetGlobals()
  })

  for (const namespace of ['browser', 'chrome'] as const) {
    describe(`${namespace} global`, () => {
      it('resolves storageGet, storageSet, tab queries, and messaging via native Promises', async () => {
        const store: Record<string, unknown> = {}
        const activeTab = { id: 11, url: 'https://chatgpt.com/', title: 'ChatGPT' }
        const httpTabs = [activeTab, { id: 22, url: 'http://localhost:3000/' }]
        let lastTabMsg: { tabId: number; message: unknown } | undefined
        let lastRuntimeMsg: unknown

        setRuntimeGlobal(namespace, {
          storage: {
            local: {
              async get(key: string) {
                return { [key]: store[key] }
              },
              async set(items: Record<string, unknown>) {
                Object.assign(store, items)
              }
            }
          },
          tabs: {
            async query(queryInfo: Record<string, unknown>) {
              if (queryInfo.active) return [activeTab]
              return httpTabs
            },
            async get(tabId: number) {
              return tabId === 11 ? activeTab : undefined
            },
            async sendMessage(tabId: number, message: unknown) {
              lastTabMsg = { tabId, message }
              return { ok: true, echo: message }
            }
          },
          runtime: {
            async sendMessage(message: unknown) {
              lastRuntimeMsg = message
              return { ok: true, from: namespace }
            }
          }
        })

        await storageSet('test_key', { count: 42 })
        assert.deepEqual(await storageGet<{ count: number }>('test_key'), { count: 42 })
        assert.equal(await storageGet('missing_key'), undefined)

        assert.deepEqual(await queryActiveTab(), activeTab)
        assert.deepEqual(await queryAllHttpTabs(), httpTabs)
        assert.deepEqual(await getTabById(11), activeTab)
        assert.equal(await getTabById(999), null)

        const tabRes = await sendTabMessage<{ ok: boolean; echo: unknown }>(11, { type: 'cs:ping' })
        assert.deepEqual(tabRes, { ok: true, echo: { type: 'cs:ping' } })
        assert.deepEqual(lastTabMsg, { tabId: 11, message: { type: 'cs:ping' } })

        const runtimeRes = await sendRuntimeMessage<{ ok: boolean; from: string }>({ type: 'bg:getSettings' })
        assert.deepEqual(runtimeRes, { ok: true, from: namespace })
        assert.deepEqual(lastRuntimeMsg, { type: 'bg:getSettings' })
      })

      it('normalizes non-Error rejections and preserves fallback values on rejected calls', async () => {
        setRuntimeGlobal(namespace, {
          storage: {
            local: {
              async get() {
                throw 'storage read failed'
              },
              async set() {
                return Promise.reject('quota exceeded')
              }
            }
          },
          tabs: {
            async query() {
              return Promise.reject(new Error('tabs query failed'))
            },
            async get() {
              return Promise.reject('tab not found')
            },
            async sendMessage() {
              return Promise.reject('no receiving end')
            }
          },
          runtime: {
            async sendMessage() {
              throw 'runtime disconnected'
            }
          }
        })

        assert.equal(await storageGet('k'), undefined)
        assert.equal(await queryActiveTab(), null)
        assert.deepEqual(await queryAllHttpTabs(), [])
        assert.equal(await getTabById(1), null)

        await assert.rejects(
          () => storageSet('k', 'v'),
          (err: unknown) => err instanceof Error && err.message === 'quota exceeded'
        )
        await assert.rejects(
          () => sendTabMessage(1, { type: 'cs:ping' }),
          (err: unknown) => err instanceof Error && err.message === 'no receiving end'
        )
        await assert.rejects(
          () => sendRuntimeMessage({ type: 'bg:getSettings' }),
          (err: unknown) => err instanceof Error && err.message === 'runtime disconnected'
        )
      })

      it('preserves Error instances when native Promise calls reject with an Error', async () => {
        const storageErr = new Error('storage error instance')
        const tabErr = new Error('tab error instance')
        const runtimeErr = new Error('runtime error instance')

        setRuntimeGlobal(namespace, {
          storage: {
            local: {
              async set() {
                throw storageErr
              }
            }
          },
          tabs: {
            async sendMessage() {
              throw tabErr
            }
          },
          runtime: {
            async sendMessage() {
              throw runtimeErr
            }
          }
        })

        await assert.rejects(
          () => storageSet('k', 'v'),
          (err: unknown) => err === storageErr
        )
        await assert.rejects(
          () => sendTabMessage(1, { type: 'cs:ping' }),
          (err: unknown) => err === tabErr
        )
        await assert.rejects(
          () => sendRuntimeMessage({ type: 'bg:getSettings' }),
          (err: unknown) => err === runtimeErr
        )
      })
    })
  }

  it('returns safe fallbacks or throws Error when extension APIs are missing', async () => {
    delete (globalThis as any).browser
    delete (globalThis as any).chrome

    assert.equal(await storageGet('missing'), undefined)
    assert.equal(await queryActiveTab(), null)
    assert.deepEqual(await queryAllHttpTabs(), [])
    assert.equal(await getTabById(1), null)

    await assert.rejects(
      () => storageSet('k', 'v'),
      (err: unknown) => err instanceof Error && /storage\.local/.test(err.message)
    )
    await assert.rejects(
      () => sendTabMessage(1, { type: 'cs:ping' }),
      (err: unknown) => err instanceof Error && /tabs\.sendMessage/.test(err.message)
    )
    await assert.rejects(
      () => sendRuntimeMessage({ type: 'bg:getSettings' }),
      (err: unknown) => err instanceof Error && /runtime\.sendMessage/.test(err.message)
    )
  })

  it('detects Firefox runtime only when browser.runtime.sendMessage and sidebarAction exist', () => {
    delete (globalThis as any).browser
    delete (globalThis as any).chrome
    assert.equal(isFirefoxRuntime(), false)

    setRuntimeGlobal('chrome', {
      runtime: { sendMessage: async () => ({}) }
    })
    assert.equal(isFirefoxRuntime(), false)

    setRuntimeGlobal('browser', {
      runtime: { sendMessage: async () => ({}) }
    })
    assert.equal(isFirefoxRuntime(), false)

    setRuntimeGlobal('browser', {
      runtime: { sendMessage: async () => ({}) },
      sidebarAction: { toggle: () => {} }
    })
    assert.equal(isFirefoxRuntime(), true)
  })
})
