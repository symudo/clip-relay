import * as assert from 'node:assert/strict'
import { describe, it } from 'node:test'
import type { SiteAdapter } from '../browser-extension/src/content/adapters/types'
import { deliverFilesToPage, deliverFileToPage } from '../browser-extension/src/content/delivery'
import { sessionStorageGet, sessionStorageRemove, sessionStorageSet } from '../browser-extension/src/shared/browserApi'

function setupMockDom(options: { confirmOnDispatch?: boolean } = {}) {
  const listeners = new Map<string, Array<() => void>>()
  let confirmedCount = 0
  let observerCb: (() => void) | null = null

  class FakeMutationObserver {
    constructor(cb: () => void) {
      observerCb = cb
    }
    observe() {}
    disconnect() {
      observerCb = null
    }
  }

  class FakeDataTransfer {
    private list: File[] = []
    items = {
      add: (file: File) => {
        this.list.push(file)
      },
      clear: () => {
        this.list = []
      }
    }
    get files(): any {
      return this.list
    }
  }

  class FakeEvent {
    type: string
    bubbles: boolean
    composed: boolean
    constructor(type: string, init?: { bubbles?: boolean; composed?: boolean }) {
      this.type = type
      this.bubbles = Boolean(init?.bubbles)
      this.composed = Boolean(init?.composed)
    }
  }

  class FakeClipboardEvent extends FakeEvent {
    clipboardData: any
    constructor(type: string, init?: any) {
      super(type, init)
      this.clipboardData = init?.clipboardData
    }
  }

  class FakeDragEvent extends FakeEvent {
    dataTransfer: any
    constructor(type: string, init?: any) {
      super(type, init)
      this.dataTransfer = init?.dataTransfer
    }
  }

  class FakeHTMLInputElement {
    type = 'file'
    disabled = false
    multiple = true
    accept = ''
    files: any = null
    hasAttribute(_name: string) {
      return false
    }
    closest(_sel: string) {
      return null
    }
    dispatchEvent(ev: FakeEvent) {
      if (ev.type === 'change' && options.confirmOnDispatch) {
        confirmedCount = 1
        observerCb?.()
      }
      return true
    }
  }

  const fakeInput = new FakeHTMLInputElement()

  const fakeEditor: any = {
    focus() {},
    contains() {
      return false
    },
    dispatchEvent(ev: FakeEvent) {
      if ((ev.type === 'paste' || ev.type === 'drop') && options.confirmOnDispatch) {
        confirmedCount = 1
        observerCb?.()
      }
      for (const fn of listeners.get(ev.type) ?? []) fn()
      return true
    }
  }

  const fakeDoc: any = {
    createTreeWalker() {
      return {
        nextNode() {
          return null
        }
      }
    },
    querySelectorAll(sel: string) {
      if (sel.includes('input[type="file"]')) return [fakeInput]
      return []
    }
  }

  const fakeScope: any = {
    ownerDocument: fakeDoc,
    contains(node: any) {
      return node === fakeInput
    },
    querySelectorAll(sel: string) {
      if (sel.includes('input[type="file"]')) return [fakeInput]
      if (sel.includes('.attachment-chip')) {
        return Array.from({ length: confirmedCount }, () => ({
          closest: () => null
        }))
      }
      return []
    }
  }

  const adapter: SiteAdapter = {
    id: 'generic',
    displayName: 'TestAI',
    matchesHost: () => true,
    defaultOrder: ['paste', 'input', 'drop'],
    findEditor: () => fakeEditor,
    findUploadScope: () => fakeScope,
    findDropTarget: () => fakeEditor,
    attachmentPreviewSelectors: ['.attachment-chip'],
    progressSelectors: []
  }

  const prev = {
    MutationObserver: (globalThis as any).MutationObserver,
    DataTransfer: (globalThis as any).DataTransfer,
    ClipboardEvent: (globalThis as any).ClipboardEvent,
    DragEvent: (globalThis as any).DragEvent,
    Event: (globalThis as any).Event,
    HTMLInputElement: (globalThis as any).HTMLInputElement,
    NodeFilter: (globalThis as any).NodeFilter
  }

  Object.assign(globalThis, {
    MutationObserver: FakeMutationObserver,
    DataTransfer: FakeDataTransfer,
    ClipboardEvent: FakeClipboardEvent,
    DragEvent: FakeDragEvent,
    Event: FakeEvent,
    HTMLInputElement: FakeHTMLInputElement,
    NodeFilter: { SHOW_TEXT: 4 }
  })

  const restore = () => {
    for (const [k, v] of Object.entries(prev)) {
      if (v === undefined) delete (globalThis as any)[k]
      else (globalThis as any)[k] = v
    }
  }

  return { adapter, doc: fakeDoc as Document, restore }
}

describe('Manual upload confirmation & explicit async states', () => {
  it('returns ok: false and confirmation: unverified for manual paste/drop/input modes when page does not confirm', async () => {
    const env = setupMockDom({ confirmOnDispatch: false })
    try {
      const file = new File(['hello'], 'sample.txt', { type: 'text/plain' })
      for (const mode of ['paste', 'drop', 'input'] as const) {
        const res = await deliverFileToPage({
          adapter: env.adapter,
          file,
          uploadMode: mode,
          verifyTimeoutMs: 20,
          doc: env.doc
        })
        assert.equal(res.ok, false, `manual mode ${mode} must not report ok: true without confirmation`)
        assert.equal(res.confirmation, 'unverified')
        assert.equal(res.strategy, mode)
        assert.ok(res.error?.includes(mode), `error message should mention channel ${mode}`)
      }
    } finally {
      env.restore()
    }
  })

  it('returns ok: true and confirmation: confirmed when manual mode confirms on page', async () => {
    const env = setupMockDom({ confirmOnDispatch: true })
    try {
      const file = new File(['hello'], 'sample.txt', { type: 'text/plain' })
      const res = await deliverFileToPage({
        adapter: env.adapter,
        file,
        uploadMode: 'paste',
        verifyTimeoutMs: 50,
        doc: env.doc
      })
      assert.equal(res.ok, true)
      assert.equal(res.confirmation, 'confirmed')
      assert.equal(res.strategy, 'paste')
      assert.equal(res.injectedCount, 1)
    } finally {
      env.restore()
    }
  })

  it('returns ok: false and confirmation: unverified for manual batch input when page does not confirm', async () => {
    const env = setupMockDom({ confirmOnDispatch: false })
    try {
      const files = [new File(['a'], 'a.txt', { type: 'text/plain' }), new File(['b'], 'b.txt', { type: 'text/plain' })]
      const res = await deliverFilesToPage({
        adapter: env.adapter,
        files,
        uploadMode: 'input',
        verifyTimeoutMs: 20,
        doc: env.doc
      })
      assert.equal(res.ok, false)
      assert.equal(res.confirmation, 'unverified')
      assert.equal(res.strategy, 'input')
      assert.equal(res.injectedCount, 0)
      assert.equal(res.failedCount, 2)
    } finally {
      env.restore()
    }
  })

  it('persists, reads, and removes background errors via chrome.storage.session helpers', async () => {
    const store = new Map<string, unknown>()
    const prevChrome = (globalThis as any).chrome
    const prevBrowser = (globalThis as any).browser
    delete (globalThis as any).browser
    ;(globalThis as any).chrome = {
      runtime: {},
      storage: {
        session: {
          get(key: string, cb: (items: Record<string, unknown>) => void) {
            cb({ [key]: store.get(key) })
          },
          set(obj: Record<string, unknown>, cb: () => void) {
            for (const [k, v] of Object.entries(obj)) store.set(k, v)
            cb()
          },
          remove(key: string, cb: () => void) {
            store.delete(key)
            cb()
          }
        }
      }
    }
    try {
      await sessionStorageSet('test_bg_err', { message: 'restricted tab', tabId: 7, timestamp: 1 })
      const loaded = await sessionStorageGet<{ message: string; tabId: number }>('test_bg_err')
      assert.equal(loaded?.message, 'restricted tab')
      assert.equal(loaded?.tabId, 7)

      await sessionStorageRemove('test_bg_err')
      const after = await sessionStorageGet('test_bg_err')
      assert.equal(after, undefined)
    } finally {
      ;(globalThis as any).chrome = prevChrome
      ;(globalThis as any).browser = prevBrowser
    }
  })
})
