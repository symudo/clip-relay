import * as assert from 'node:assert/strict'
import { afterEach, beforeEach, describe, it } from 'node:test'
import {
  ArchiveReassemblyStore,
  MemoryReassemblyBackend
} from '../browser-extension/src/background/archiveReassemblyStore'
import { OVERLAY_HOST_ID } from '../browser-extension/src/content/delivery'
import { initContentScript } from '../browser-extension/src/content/index'
import { SIDE_PANEL_FALLBACK_HINT } from '../browser-extension/src/shared/recovery'
import {
  DEFAULT_SETTINGS,
  type ExtensionSettings,
  SETTINGS_STORAGE_KEY
} from '../browser-extension/src/shared/settings'
import { encodeArchiveParts } from '../protocol/ts/archiveEnvelope'

class FakeDataTransfer {
  private fileList: File[] = []

  public readonly items = {
    add: (file: File) => {
      this.fileList.push(file)
    },
    clear: () => {
      this.fileList = []
    }
  }

  public get files(): File[] {
    return this.fileList
  }

  public clearData(): void {
    this.fileList = []
  }
}

class FakeClipboardEvent extends Event {
  public readonly clipboardData: FakeDataTransfer | null

  constructor(
    type: string,
    init: { bubbles?: boolean; cancelable?: boolean; composed?: boolean; clipboardData?: FakeDataTransfer | null } = {}
  ) {
    super(type, init)
    this.clipboardData = init.clipboardData ?? null
  }
}

class FakeElement {
  public readonly nodeType = 1
  public readonly tagName: string
  public id = ''
  public className = ''
  public type = ''
  public value = ''
  public textContent = ''
  public innerText = ''
  public disabled = false
  public multiple = true
  public accept = ''
  public webkitdirectory = false
  public files: File[] = []
  public parentNode: FakeElement | null = null
  public parentElement: FakeElement | null = null
  public children: FakeElement[] = []
  public ownerDocument!: FakeDocument
  public shadowRootRef: FakeShadowRoot | null = null
  public readonly style: Record<string, string> = {}
  private readonly attrs = new Map<string, string>()
  private readonly listeners = new Map<string, Array<(evt: any) => void>>()

  constructor(tag: string, ownerDocument: FakeDocument) {
    this.tagName = tag.toUpperCase()
    this.ownerDocument = ownerDocument
  }

  public get isConnected(): boolean {
    let cur: FakeElement | null = this
    while (cur) {
      if (cur === this.ownerDocument.documentElement || cur === this.ownerDocument.body) return true
      cur = cur.parentNode
    }
    return false
  }

  public get firstChild(): FakeElement | null {
    return this.children[0] ?? null
  }

  public get nextSibling(): FakeElement | null {
    if (!this.parentNode) return null
    const idx = this.parentNode.children.indexOf(this)
    return idx >= 0 ? (this.parentNode.children[idx + 1] ?? null) : null
  }

  public setAttribute(name: string, value: string): void {
    if (name === 'id') this.id = value
    if (name === 'class') this.className = value
    if (name === 'type') this.type = value
    this.attrs.set(name, value)
  }

  public getAttribute(name: string): string | null {
    return this.attrs.get(name) ?? null
  }

  public hasAttribute(name: string): boolean {
    return this.attrs.has(name)
  }

  public focus(): void {
    this.ownerDocument.activeElement = this
  }

  public appendChild(child: FakeElement): FakeElement {
    if (child.parentNode) child.remove()
    child.parentNode = this
    child.parentElement = this
    child.ownerDocument = this.ownerDocument
    this.children.push(child)
    return child
  }

  public remove(): void {
    if (!this.parentNode) return
    const idx = this.parentNode.children.indexOf(this)
    if (idx >= 0) this.parentNode.children.splice(idx, 1)
    this.parentNode = null
    this.parentElement = null
  }

  public attachShadow(): FakeShadowRoot {
    this.shadowRootRef = new FakeShadowRoot(this.ownerDocument)
    return this.shadowRootRef
  }

  public getBoundingClientRect(): DOMRect {
    return {
      x: 0,
      y: 0,
      top: 0,
      left: 0,
      right: 400,
      bottom: 80,
      width: 400,
      height: 80,
      toJSON: () => ({})
    } as DOMRect
  }

  public contains(node: FakeElement | null): boolean {
    let cur: FakeElement | null = node
    while (cur) {
      if (cur === this) return true
      cur = cur.parentNode
    }
    return false
  }

  public closest(selector: string): FakeElement | null {
    let cur: FakeElement | null = this
    while (cur) {
      if (cur.matches(selector)) return cur
      cur = cur.parentElement
    }
    return null
  }

  public matches(selector: string): boolean {
    const parts = selector
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean)
    return parts.some((part) => {
      if (part === 'textarea') return this.tagName === 'TEXTAREA'
      if (part === 'form') return this.tagName === 'FORM'
      if (part === 'form textarea') return this.tagName === 'TEXTAREA' && Boolean(this.parentElement?.matches('form'))
      if (part === 'input[type="file"]') return this.tagName === 'INPUT' && this.type === 'file'
      if (part === '[data-testid*="attachment"]') return (this.getAttribute('data-testid') ?? '').includes('attachment')
      if (part === `[id="${this.id}"]`) return Boolean(this.id)
      return false
    })
  }

  public querySelectorAll(selector: string): FakeElement[] {
    const out: FakeElement[] = []
    const visit = (node: FakeElement) => {
      for (const child of node.children) {
        if (child.matches(selector)) out.push(child)
        visit(child)
      }
    }
    visit(this)
    return out
  }

  public querySelector(selector: string): FakeElement | null {
    return this.querySelectorAll(selector)[0] ?? null
  }

  public addEventListener(type: string, fn: (evt: any) => void): void {
    const list = this.listeners.get(type) ?? []
    list.push(fn)
    this.listeners.set(type, list)
  }

  public removeEventListener(type: string, fn: (evt: any) => void): void {
    const list = this.listeners.get(type) ?? []
    const idx = list.indexOf(fn)
    if (idx >= 0) list.splice(idx, 1)
  }

  public dispatchEvent(evt: any): boolean {
    const list = [...(this.listeners.get(evt.type) ?? [])]
    for (const fn of list) fn(evt)
    return !evt.defaultPrevented
  }
}

class FakeShadowRoot {
  public children: FakeElement[] = []
  constructor(private readonly ownerDocument: FakeDocument) {}

  public appendChild(child: FakeElement): FakeElement {
    if (child.parentNode) child.remove()
    child.parentNode = this as unknown as FakeElement
    child.ownerDocument = this.ownerDocument
    this.children.push(child)
    return child
  }
}

class FakeDocument {
  public readonly documentElement: FakeElement
  public readonly body: FakeElement
  public activeElement: FakeElement | null = null
  private readonly listeners = new Map<string, Array<{ fn: (evt: any) => void; capture: boolean }>>()
  public captureKeydownRegistered = false

  constructor() {
    this.documentElement = new FakeElement('html', this)
    this.body = new FakeElement('body', this)
    this.documentElement.appendChild(this.body)
  }

  public addEventListener(type: string, fn: (evt: any) => void, options?: boolean | { capture?: boolean }): void {
    const capture = typeof options === 'boolean' ? options : Boolean(options?.capture)
    if (type === 'keydown' && capture) this.captureKeydownRegistered = true
    const list = this.listeners.get(type) ?? []
    list.push({ fn, capture })
    this.listeners.set(type, list)
  }

  public removeEventListener(type: string, fn: (evt: any) => void): void {
    const list = this.listeners.get(type) ?? []
    const idx = list.findIndex((entry) => entry.fn === fn)
    if (idx >= 0) list.splice(idx, 1)
  }

  public dispatchEvent(evt: any): boolean {
    const list = [...(this.listeners.get(evt.type) ?? [])]
    for (const entry of list) entry.fn(evt)
    return !evt.defaultPrevented
  }

  public createElement(tag: string): FakeElement {
    return new FakeElement(tag, this)
  }

  public getElementById(id: string): FakeElement | null {
    const visit = (node: FakeElement): FakeElement | null => {
      if (node.id === id) return node
      for (const child of node.children) {
        const hit = visit(child)
        if (hit) return hit
      }
      return null
    }
    return visit(this.documentElement)
  }

  public querySelectorAll(selector: string): FakeElement[] {
    return this.documentElement.querySelectorAll(selector)
  }

  public querySelector(selector: string): FakeElement | null {
    return this.querySelectorAll(selector)[0] ?? null
  }

  public createTreeWalker(): { nextNode: () => null } {
    return { nextNode: () => null }
  }
}

interface SyntheticPasteEvent {
  type: 'paste'
  isTrusted: boolean
  target: FakeElement
  clipboardData: {
    items: Array<{ kind: string }>
    getData: (mime: string) => string
  }
  defaultPrevented: boolean
  propagationStopped: boolean
  immediatePropagationStopped: boolean
  preventDefault: () => void
  stopPropagation: () => void
  stopImmediatePropagation: () => void
}

function makePasteEvent(text: string, target: FakeElement, isTrusted: boolean): SyntheticPasteEvent {
  const ev: SyntheticPasteEvent = {
    type: 'paste',
    isTrusted,
    target,
    clipboardData: {
      items: [{ kind: 'string' }],
      getData: (mime: string) => (mime === 'text/plain' ? text : '')
    },
    defaultPrevented: false,
    propagationStopped: false,
    immediatePropagationStopped: false,
    preventDefault() {
      ev.defaultPrevented = true
    },
    stopPropagation() {
      ev.propagationStopped = true
    },
    stopImmediatePropagation() {
      ev.immediatePropagationStopped = true
    }
  }
  return ev
}

async function makeArchiveEnvelopeText(transferId: string, totalParts = 2): Promise<string> {
  const raw = new Uint8Array(totalParts > 1 ? 70 * 1024 : 256)
  raw.fill(transferId.charCodeAt(0) & 0xff)
  const { parts } = await encodeArchiveParts(raw, {
    name: `${transferId}.zip`,
    transferId,
    partRawBytes: totalParts > 1 ? 64 * 1024 : 0,
    files: 1
  })
  assert.equal(parts.length, totalParts)
  return parts[0]
}

const SAMPLE_BLOCKCLIP = [
  'File: src/a.ts',
  '```ts',
  'export const a = 1',
  '```',
  '',
  'File: src/b.ts',
  '```ts',
  'export const b = 2',
  '```'
].join('\n')

async function flushMicrotasks(): Promise<void> {
  await Promise.resolve()
  await new Promise<void>((resolve) => setImmediate(resolve))
}

async function waitFor(predicate: () => boolean | Promise<boolean>, timeoutMs = 1500, intervalMs = 5): Promise<void> {
  const deadline = Date.now() + timeoutMs
  while (true) {
    if (await predicate()) return
    if (Date.now() >= deadline) {
      throw new Error(`waitFor timed out after ${timeoutMs}ms`)
    }
    await new Promise((resolve) => setTimeout(resolve, intervalMs))
  }
}

interface ContentTestHarness {
  doc: FakeDocument
  editor: FakeElement
  fileInput: FakeElement
  pasteListeners: Array<(e: any) => void>
  sentMessages: any[]
  deliveredFiles: File[][]
  scheduledDelays: number[]
  storageSetCalls: Array<Record<string, unknown>>
  getActiveTimerCount: () => number
  getSettingsReadCount: () => number
  dispatchPaste: (ev: SyntheticPasteEvent) => void
  dispatchKeyDown: (init: {
    key: string
    code?: string
    altKey?: boolean
    shiftKey?: boolean
    ctrlKey?: boolean
    metaKey?: boolean
  }) => { defaultPrevented: boolean; propagationStopped: boolean }
  dispatchRuntimeMessage: (msg: any) => Promise<any>
  cleanup: () => void
}

function setupContentHarness(options: {
  settings?: Partial<ExtensionSettings>
  onRuntimeMessage?: (msg: any) => Promise<any>
}): ContentTestHarness {
  const origSetTimeout = globalThis.setTimeout
  const origClearTimeout = globalThis.clearTimeout
  const activeTimers = new Set<ReturnType<typeof setTimeout>>()
  const scheduledDelays: number[] = []

  ;(globalThis as any).setTimeout = ((
    callback: (...args: any[]) => void,
    delay?: number,
    ...args: any[]
  ): ReturnType<typeof setTimeout> => {
    scheduledDelays.push(delay ?? 0)
    const id = origSetTimeout(
      (...cbArgs: any[]) => {
        activeTimers.delete(id)
        callback(...cbArgs)
      },
      delay,
      ...args
    )
    activeTimers.add(id)
    return id
  }) as typeof setTimeout
  ;(globalThis as any).clearTimeout = ((id?: ReturnType<typeof setTimeout>) => {
    if (id !== undefined) activeTimers.delete(id)
    origClearTimeout(id)
  }) as typeof clearTimeout

  const prevGlobals = {
    window: (globalThis as any).window,
    document: (globalThis as any).document,
    location: (globalThis as any).location,
    chrome: (globalThis as any).chrome,
    browser: (globalThis as any).browser,
    getComputedStyle: (globalThis as any).getComputedStyle,
    DataTransfer: (globalThis as any).DataTransfer,
    ClipboardEvent: (globalThis as any).ClipboardEvent,
    HTMLInputElement: (globalThis as any).HTMLInputElement,
    HTMLTextAreaElement: (globalThis as any).HTMLTextAreaElement,
    MutationObserver: (globalThis as any).MutationObserver,
    NodeFilter: (globalThis as any).NodeFilter
  }

  const doc = new FakeDocument()
  const form = doc.createElement('form')
  const editor = doc.createElement('textarea')
  const fileInput = doc.createElement('input')
  fileInput.setAttribute('type', 'file')
  form.appendChild(editor)
  form.appendChild(fileInput)
  doc.body.appendChild(form)
  editor.focus()

  const observers = new Set<{ target: FakeElement | null; cb: (records: MutationRecord[]) => void }>()
  const deliveredFiles: File[][] = []
  fileInput.addEventListener('change', () => {
    if (fileInput.files.length > 0) {
      deliveredFiles.push([...fileInput.files])
      for (const file of fileInput.files) {
        const chip = doc.createElement('div')
        chip.setAttribute('data-testid', 'attachment-chip')
        chip.textContent = file.name
        form.appendChild(chip)
        for (const obs of observers) {
          if (obs.target?.contains(form)) {
            obs.cb([
              {
                type: 'childList',
                target: form,
                addedNodes: [chip],
                removedNodes: [],
                attributeName: null
              } as unknown as MutationRecord
            ])
          }
        }
      }
    }
  })

  const pasteListeners: Array<(e: any) => void> = []
  const messageListeners: Array<(msg: any, sender: any, sendResponse: (res: any) => void) => unknown> = []
  const sentMessages: any[] = []
  const storageSetCalls: Array<Record<string, unknown>> = []
  let settingsReadCount = 0
  const settings: ExtensionSettings = { ...DEFAULT_SETTINGS, ...options.settings }
  const storageData: Record<string, unknown> = {
    [SETTINGS_STORAGE_KEY]: settings
  }

  const fakeWindow: Record<string, any> = {
    __clipRelayContentLoaded: false,
    addEventListener(type: string, fn: (e: any) => void) {
      if (type === 'paste') pasteListeners.push(fn)
    },
    removeEventListener(type: string, fn: (e: any) => void) {
      if (type === 'paste') {
        const idx = pasteListeners.indexOf(fn)
        if (idx >= 0) pasteListeners.splice(idx, 1)
      }
    },
    getComputedStyle() {
      return { display: 'block', visibility: 'visible', opacity: '1' }
    }
  }

  const fakeChrome = {
    runtime: {
      id: 'clip-relay-test-ext-id',
      async sendMessage(msg: any) {
        sentMessages.push(msg)
        if (options.onRuntimeMessage) return options.onRuntimeMessage(msg)
        if (msg?.type === 'bg:pushArchivePart') {
          return { ok: true, complete: false, progress: { receivedParts: [1], total: 2, name: 'test.zip' } }
        }
        return { ok: true }
      },
      onMessage: {
        addListener(fn: (msg: any, sender: any, sendResponse: (res: any) => void) => unknown) {
          messageListeners.push(fn)
        }
      }
    },
    storage: {
      local: {
        async get(key: string) {
          if (key === SETTINGS_STORAGE_KEY) settingsReadCount++
          return { [key]: storageData[key] }
        },
        async set(items: Record<string, unknown>) {
          storageSetCalls.push(items)
          Object.assign(storageData, items)
        }
      },
      onChanged: {
        addListener() {}
      }
    }
  }

  ;(globalThis as any).window = fakeWindow
  ;(globalThis as any).document = doc
  ;(globalThis as any).location = { hostname: 'example.com' }
  ;(globalThis as any).chrome = fakeChrome
  delete (globalThis as any).browser
  ;(globalThis as any).getComputedStyle = fakeWindow.getComputedStyle
  ;(globalThis as any).DataTransfer = FakeDataTransfer
  ;(globalThis as any).ClipboardEvent = FakeClipboardEvent
  ;(globalThis as any).HTMLInputElement = FakeElement
  ;(globalThis as any).HTMLTextAreaElement = FakeElement
  ;(globalThis as any).MutationObserver = class {
    private readonly entry: { target: FakeElement | null; cb: (records: MutationRecord[]) => void }
    constructor(cb: (records: MutationRecord[]) => void) {
      this.entry = { target: null, cb }
    }
    observe(target: FakeElement) {
      this.entry.target = target
      observers.add(this.entry)
    }
    disconnect() {
      this.entry.target = null
      observers.delete(this.entry)
    }
  }
  ;(globalThis as any).NodeFilter = { SHOW_TEXT: 4 }

  initContentScript()

  return {
    doc,
    editor,
    fileInput,
    pasteListeners,
    sentMessages,
    deliveredFiles,
    scheduledDelays,
    storageSetCalls,
    getActiveTimerCount: () => activeTimers.size,
    getSettingsReadCount: () => settingsReadCount,
    dispatchPaste(ev: SyntheticPasteEvent) {
      for (const fn of [...pasteListeners]) fn(ev)
    },
    dispatchKeyDown(init) {
      const ev = {
        type: 'keydown',
        key: init.key,
        code: init.code ?? '',
        altKey: Boolean(init.altKey),
        shiftKey: Boolean(init.shiftKey),
        ctrlKey: Boolean(init.ctrlKey),
        metaKey: Boolean(init.metaKey),
        defaultPrevented: false,
        propagationStopped: false,
        preventDefault() {
          ev.defaultPrevented = true
        },
        stopPropagation() {
          ev.propagationStopped = true
        }
      }
      doc.dispatchEvent(ev)
      return { defaultPrevented: ev.defaultPrevented, propagationStopped: ev.propagationStopped }
    },
    async dispatchRuntimeMessage(msg: any): Promise<any> {
      return await new Promise((resolve) => {
        let handled = false
        for (const fn of [...messageListeners]) {
          const ret = fn(msg, {}, (res) => {
            handled = true
            resolve(res)
          })
          if (ret && typeof (ret as Promise<unknown>).then === 'function') {
            handled = true
            void (ret as Promise<unknown>).then(resolve)
            return
          }
          if (ret === true) {
            handled = true
            return
          }
        }
        if (!handled) resolve(undefined)
      })
    },
    cleanup() {
      for (const id of activeTimers) {
        origClearTimeout(id)
      }
      activeTimers.clear()
      ;(globalThis as any).setTimeout = origSetTimeout
      ;(globalThis as any).clearTimeout = origClearTimeout
      for (const [key, val] of Object.entries(prevGlobals)) {
        if (val === undefined) {
          delete (globalThis as any)[key]
        } else {
          ;(globalThis as any)[key] = val
        }
      }
    }
  }
}

describe('Content script onPaste trusted event guard', () => {
  let harness: ContentTestHarness | null = null

  beforeEach(() => {
    harness = null
  })

  afterEach(async () => {
    await flushMicrotasks()
    harness?.cleanup()
    harness = null
  })

  it('ignores untrusted CR-ARCHIVE-V1 paste events and still handles subsequent trusted pastes', async () => {
    harness = setupContentHarness({})
    await waitFor(() => harness!.getSettingsReadCount() > 0)
    await flushMicrotasks()

    const archiveText = await makeArchiveEnvelopeText('archive-trusted-check', 2)
    const untrusted = makePasteEvent(archiveText, harness.editor, false)
    harness.dispatchPaste(untrusted)
    await flushMicrotasks()

    assert.equal(untrusted.defaultPrevented, false)
    assert.equal(untrusted.propagationStopped, false)
    assert.equal(harness.sentMessages.filter((m) => m?.type === 'bg:pushArchivePart').length, 0)
    assert.equal(harness.pasteListeners.length, 1, 'untrusted paste must not detach the paste listener')

    const trusted = makePasteEvent(archiveText, harness.editor, true)
    harness.dispatchPaste(trusted)
    await waitFor(() => harness!.sentMessages.some((m) => m?.type === 'bg:pushArchivePart'))

    assert.equal(trusted.defaultPrevented, true)
    assert.equal(trusted.propagationStopped, true)
    assert.equal(trusted.immediatePropagationStopped, true)
    const pushMsgs = harness.sentMessages.filter((m) => m?.type === 'bg:pushArchivePart')
    assert.equal(pushMsgs.length, 1)
    assert.equal(pushMsgs[0].rawText, archiveText)
  })

  it('ignores untrusted BlockClip paste events (auto-intercept off) and shows action pill for trusted paste', async () => {
    harness = setupContentHarness({
      settings: { autoInterceptBlockClip: false }
    })
    await waitFor(() => harness!.getSettingsReadCount() > 0)
    await flushMicrotasks()

    const untrusted = makePasteEvent(SAMPLE_BLOCKCLIP, harness.editor, false)
    harness.dispatchPaste(untrusted)
    await flushMicrotasks()

    assert.equal(untrusted.defaultPrevented, false)
    assert.equal(harness.doc.getElementById(OVERLAY_HOST_ID), null)
    assert.equal(harness.deliveredFiles.length, 0)

    const trusted = makePasteEvent(SAMPLE_BLOCKCLIP, harness.editor, true)
    harness.dispatchPaste(trusted)
    await waitFor(() => harness!.doc.getElementById(OVERLAY_HOST_ID) !== null)

    assert.equal(trusted.defaultPrevented, false, 'manual BlockClip mode shows action pill without preventing default')
    assert.ok(harness.doc.getElementById(OVERLAY_HOST_ID), 'trusted BlockClip paste should mount overlay action pill')
  })

  it('ignores untrusted BlockClip paste events (auto-intercept on) and delivers for trusted paste', async () => {
    harness = setupContentHarness({
      settings: { autoInterceptBlockClip: true, restoreMode: 'zip' }
    })
    await waitFor(() => harness!.getSettingsReadCount() > 0)
    await flushMicrotasks()

    const untrusted = makePasteEvent(SAMPLE_BLOCKCLIP, harness.editor, false)
    harness.dispatchPaste(untrusted)
    await flushMicrotasks()

    assert.equal(untrusted.defaultPrevented, false)
    assert.equal(harness.deliveredFiles.length, 0)

    const trusted = makePasteEvent(SAMPLE_BLOCKCLIP, harness.editor, true)
    harness.dispatchPaste(trusted)
    await waitFor(() => harness!.deliveredFiles.length === 1)

    assert.equal(trusted.defaultPrevented, true)
    assert.equal(harness.deliveredFiles.length, 1)
    assert.equal(harness.deliveredFiles[0].length, 1)
    assert.ok(harness.deliveredFiles[0][0].name.endsWith('.zip'))
  })

  it('ignores untrusted long plain text paste events and converts trusted long text into a file', async () => {
    harness = setupContentHarness({
      settings: { autoInterceptLongText: true, longTextThreshold: 100 }
    })
    await waitFor(() => harness!.getSettingsReadCount() > 0)
    await flushMicrotasks()

    const longText = 'Lorem ipsum dolor sit amet. '.repeat(20)
    const untrusted = makePasteEvent(longText, harness.editor, false)
    harness.dispatchPaste(untrusted)
    await flushMicrotasks()

    assert.equal(untrusted.defaultPrevented, false)
    assert.equal(harness.deliveredFiles.length, 0)

    const trusted = makePasteEvent(longText, harness.editor, true)
    harness.dispatchPaste(trusted)
    await waitFor(() => harness!.deliveredFiles.length === 1)

    assert.equal(trusted.defaultPrevented, true)
    assert.equal(harness.deliveredFiles.length, 1)
    assert.equal(harness.deliveredFiles[0].length, 1)
  })

  it('prevents untrusted paste events on Tab 2 from evicting a pending Tab 1 transfer in ArchiveReassemblyStore', async () => {
    const store = new ArchiveReassemblyStore(new MemoryReassemblyBackend())
    const legitPart1 = await makeArchiveEnvelopeText('legit-transfer-1', 2)
    await store.pushText(legitPart1, { intent: 'quick_inject', tabId: 1 })

    harness = setupContentHarness({
      onRuntimeMessage: async (msg) => {
        if (msg?.type === 'bg:pushArchivePart') {
          const result = await store.pushText(msg.rawText, {
            intent: msg.intent,
            restoreMode: msg.restoreMode,
            tabId: 2
          })
          return {
            ok: true,
            complete: result.complete,
            progress: result.summary
          }
        }
        return { ok: true }
      }
    })
    await waitFor(() => harness!.getSettingsReadCount() > 0)
    await flushMicrotasks()

    // Dispatch 4 untrusted paste events on Tab 2 attempting to exceed MAX_PENDING_TRANSFERS (4)
    for (let i = 1; i <= 4; i++) {
      const ev = makePasteEvent(await makeArchiveEnvelopeText(`evict-${i}`, 2), harness.editor, false)
      harness.dispatchPaste(ev)
    }
    await flushMicrotasks()

    assert.equal(harness.sentMessages.filter((m) => m?.type === 'bg:pushArchivePart').length, 0)
    const pendingAfterUntrusted = await store.getPending()
    assert.equal(pendingAfterUntrusted?.id, 'legit-transfer-1')

    // Control: a trusted paste event still reaches bg:pushArchivePart
    const controlEv = makePasteEvent(await makeArchiveEnvelopeText('trusted-control', 2), harness.editor, true)
    harness.dispatchPaste(controlEv)
    await waitFor(async () => (await store.getPending())?.id === 'trusted-control')

    const pushMsgs = harness.sentMessages.filter((m) => m?.type === 'bg:pushArchivePart')
    assert.equal(pushMsgs.length, 1)
    const pendingAfterTrusted = await store.getPending()
    assert.equal(pendingAfterTrusted?.id, 'trusted-control')
  })

  it('blocks plain-text secret injection via cs:triggerClipboardAsFile and long-text paste when excludeSensitiveByDefault is enabled', async () => {
    const secretText = `${'Normal context line for upload.\n'.repeat(8)}GITHUB_TOKEN=ghp_A9kL2mN8pQ4rS7tU1vW5xY3zB6cD0eF9gH2j\n`
    const origNavigator = Object.getOwnPropertyDescriptor(globalThis, 'navigator')
    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      writable: true,
      value: {
        clipboard: {
          readText: async () => secretText
        }
      }
    })

    try {
      harness = setupContentHarness({
        settings: {
          excludeSensitiveByDefault: true,
          autoInterceptLongText: true,
          longTextThreshold: 50
        }
      })
      await waitFor(() => harness!.getSettingsReadCount() > 0)
      await flushMicrotasks()

      // 1. Hotkey / context-menu trigger must intercept secret plain text and show warning toast
      const triggerRes = await harness.dispatchRuntimeMessage({ type: 'cs:triggerClipboardAsFile' })
      assert.equal(triggerRes?.ok, false)
      assert.equal(harness.deliveredFiles.length, 0)
      assert.ok(harness.doc.getElementById(OVERLAY_HOST_ID), 'warning toast should be shown on secret block')

      // 2. Trusted long-text paste must also block attachment injection when secrets are detected
      const trustedPaste = makePasteEvent(secretText, harness.editor, true)
      harness.dispatchPaste(trustedPaste)
      await flushMicrotasks()
      assert.equal(trustedPaste.defaultPrevented, true)
      assert.equal(harness.deliveredFiles.length, 0)

      // 3. When excludeSensitiveByDefault is disabled, plain-text trigger proceeds normally
      harness.cleanup()
      harness = setupContentHarness({
        settings: {
          excludeSensitiveByDefault: false,
          autoInterceptLongText: true,
          longTextThreshold: 50
        }
      })
      await waitFor(() => harness!.getSettingsReadCount() > 0)
      await flushMicrotasks()

      const allowedRes = await harness.dispatchRuntimeMessage({ type: 'cs:triggerClipboardAsFile' })
      assert.equal(allowedRes?.ok, true)
      assert.equal(harness.deliveredFiles.length, 1)
    } finally {
      if (origNavigator) {
        Object.defineProperty(globalThis, 'navigator', origNavigator)
      } else {
        delete (globalThis as any).navigator
      }
    }
  })

  it('uses timed auto-dismiss by default for paste-intercept toasts without hijacking host Escape', async () => {
    harness = setupContentHarness({
      settings: { autoInterceptBlockClip: true, restoreMode: 'zip' }
    })
    await waitFor(() => harness!.getSettingsReadCount() > 0)
    await flushMicrotasks()

    assert.equal(
      harness.doc.captureKeydownRegistered,
      false,
      'Content script must not register a capture-phase document keydown listener'
    )

    harness.scheduledDelays.length = 0
    harness.dispatchPaste(makePasteEvent(SAMPLE_BLOCKCLIP, harness.editor, true))
    await waitFor(() => harness!.deliveredFiles.length === 1)
    await flushMicrotasks()

    const host = harness.doc.getElementById(OVERLAY_HOST_ID)
    assert.ok(host?.shadowRootRef, 'Default timed paste-undo toast should mount')
    assert.equal(
      harness.scheduledDelays.includes(10_000),
      true,
      'Default persistentActionToasts=false should schedule the 10s auto-dismiss timer'
    )
    const toast = host.shadowRootRef.children.find((c) => c.className === 'bc-toast')
    assert.ok(
      toast?.children.find((c) => c.className === 'bc-close'),
      'Timed actionable toast must still have close button'
    )

    // Host page Escape must NOT be intercepted globally while toast is visible
    const escKey = harness.dispatchKeyDown({ key: 'Escape' })
    assert.equal(escKey.defaultPrevented, false)
    assert.equal(escKey.propagationStopped, false)
    assert.ok(harness.doc.getElementById(OVERLAY_HOST_ID), 'Host Escape must not silently swallow/dismiss toast')
  })

  it('supports opt-in persistentActionToasts=true, Alt+Shift+U recovery, and detached-editor fallback feedback', async () => {
    harness = setupContentHarness({
      settings: { autoInterceptLongText: true, longTextThreshold: 100, persistentActionToasts: true }
    })
    await waitFor(() => harness!.getSettingsReadCount() > 0)
    await flushMicrotasks()

    // 1. When no paste-undo toast is visible, Alt+Shift+U must be ignored completely
    const idleUndo = harness.dispatchKeyDown({ key: 'U', code: 'KeyU', altKey: true, shiftKey: true })
    assert.equal(idleUndo.defaultPrevented, false)
    assert.equal(idleUndo.propagationStopped, false)

    // 2. Trusted long-text paste mounts a persistent "改贴原文" toast without scheduling a dismiss timer
    const longText = 'Persistent paste recovery test payload. '.repeat(6)
    harness.scheduledDelays.length = 0
    const trusted = makePasteEvent(longText, harness.editor, true)
    harness.dispatchPaste(trusted)
    await waitFor(() => harness!.deliveredFiles.length === 1)
    await flushMicrotasks()

    const host = harness.doc.getElementById(OVERLAY_HOST_ID)
    assert.ok(host?.shadowRootRef, 'Overlay host should be mounted for persistent paste-undo toast')
    const toast = host.shadowRootRef.children.find((c) => c.className === 'bc-toast')
    assert.ok(toast, 'Paste-undo toast should exist')
    const undoBtn = toast.children.find((c) => c.className === 'bc-btn')
    const closeBtn = toast.children.find((c) => c.className === 'bc-close')
    assert.equal(undoBtn?.textContent, '改贴原文')
    assert.equal(undoBtn?.getAttribute('aria-keyshortcuts'), 'Alt+Shift+U')
    assert.ok(closeBtn, 'Actionable paste-undo toast must render a close button')
    // No 10s dismiss timer should be scheduled in persistent mode
    assert.equal(harness.scheduledDelays.includes(10_000), false)

    // 3. Alt+Shift+U triggers "改贴原文", restores original text into connected editor, and dismisses toast
    const undoKey = harness.dispatchKeyDown({ key: 'U', code: 'KeyU', altKey: true, shiftKey: true })
    assert.equal(undoKey.defaultPrevented, true)
    assert.equal(undoKey.propagationStopped, true)
    assert.equal(harness.editor.value, longText)
    assert.equal(harness.doc.getElementById(OVERLAY_HOST_ID), null)

    // 4. Subsequent Alt+Shift+U is ignored once toast is gone
    const afterUndoKey = harness.dispatchKeyDown({ key: 'U', code: 'KeyU', altKey: true, shiftKey: true })
    assert.equal(afterUndoKey.defaultPrevented, false)

    // 5. If SPA navigation detaches the original editor before undo, triggerUndo shows fallback toast without mutating detached editor
    harness.editor.value = ''
    harness.dispatchPaste(makePasteEvent(longText, harness.editor, true))
    await waitFor(() => harness!.deliveredFiles.length === 2)
    await flushMicrotasks()
    assert.ok(harness.doc.getElementById(OVERLAY_HOST_ID))

    // Simulate SPA conversation switch detaching the original editor node
    harness.editor.remove()
    assert.equal(harness.editor.isConnected, false)

    const detachedUndo = harness.dispatchKeyDown({ key: 'U', code: 'KeyU', altKey: true, shiftKey: true })
    assert.equal(detachedUndo.defaultPrevented, true)
    assert.equal(harness.editor.value, '', 'Detached editor must not be mutated')
    const fallbackHost = harness.doc.getElementById(OVERLAY_HOST_ID)
    const fallbackToast = fallbackHost?.shadowRootRef?.children.find((c) => c.className === 'bc-toast')
    assert.ok(fallbackToast, 'Fallback toast must be shown when original editor is detached')
    const fallbackText = fallbackToast.children.find((c) => c.className === 'bc-toast-text')?.textContent ?? ''
    assert.match(fallbackText, /原输入框已失效/)

    // 6. Sticky paste-undo toast (durationMs = 0) dismisses on unhandled bubbling Escape without hijacking host Escape
    harness.doc.body.appendChild(harness.editor)
    harness.dispatchPaste(makePasteEvent(longText, harness.editor, true))
    await waitFor(() => harness!.deliveredFiles.length === 3)
    await flushMicrotasks()
    assert.ok(harness.doc.getElementById(OVERLAY_HOST_ID))

    const stickyEsc = harness.dispatchKeyDown({ key: 'Escape' })
    assert.equal(stickyEsc.defaultPrevented, false)
    assert.equal(stickyEsc.propagationStopped, false)
    assert.equal(
      harness.doc.getElementById(OVERLAY_HOST_ID),
      null,
      'Unhandled bubbling Escape should dismiss sticky toast'
    )
  })

  it('shows sticky secret-blocked toast on long paste and redacts & attaches via primary button without re-blocking', async () => {
    const githubSecret = 'ghp_A9kL2mN8pQ4rS7tU1vW5xY3zB6cD0eF9gH2j'
    const awsSecret = 'AKIA7K9M2P4Q8R6T3V5W'
    const secretText = [
      'Normal server log line for upload.'.repeat(6),
      `GITHUB_TOKEN=${githubSecret}`,
      `AWS_ACCESS_KEY_ID=${awsSecret}`
    ].join('\n')

    harness = setupContentHarness({
      settings: {
        excludeSensitiveByDefault: true,
        autoInterceptLongText: true,
        longTextThreshold: 50
      }
    })
    await waitFor(() => harness!.getSettingsReadCount() > 0)
    await flushMicrotasks()

    const pasteEv = makePasteEvent(secretText, harness.editor, true)
    harness.dispatchPaste(pasteEv)
    await waitFor(() => harness!.doc.getElementById(OVERLAY_HOST_ID) !== null)
    await flushMicrotasks()

    assert.equal(pasteEv.defaultPrevented, true)
    assert.equal(harness.deliveredFiles.length, 0)
    assert.equal(harness.getActiveTimerCount(), 0, 'sticky secret toast must not schedule auto-dismiss timer')
    assert.equal(harness.storageSetCalls.length, 0, 'must never persist intercepted secret text to chrome.storage')

    const host = harness.doc.getElementById(OVERLAY_HOST_ID)
    assert.ok(host?.shadowRootRef)
    const toast = host.shadowRootRef.children.find((c) => c.getAttribute('class') === 'bc-toast')
    assert.ok(toast)
    assert.equal(toast.getAttribute('data-kind'), 'error')
    assert.equal(toast.getAttribute('role'), 'alert')

    const toastText = toast.children.find((c) => c.getAttribute('class') === 'bc-toast-text')?.textContent ?? ''
    assert.match(toastText, /2 处敏感密钥/)
    assert.match(toastText, /GITHUB_TOKEN/)
    assert.match(toastText, /AWS_ACCESS_KEY/)

    const buttons = toast.children.filter((c) => c.tagName === 'BUTTON')
    assert.equal(buttons.length, 3, 'should render primary redact button, open sidepanel button, and close button')
    assert.equal(buttons[0].textContent, '脱敏并附加')
    assert.equal(buttons[0].getAttribute('data-primary'), '1')
    assert.equal(buttons[1].textContent, '打开侧边栏')
    assert.equal(buttons[1].getAttribute('data-primary'), '0')
    assert.equal(buttons[2].getAttribute('class'), 'bc-close')

    // Clicking primary button redacts secrets, attaches sanitized file, and shows confirmation toast
    buttons[0].dispatchEvent({ type: 'click', defaultPrevented: false })
    await waitFor(() => harness!.deliveredFiles.length === 1)
    await flushMicrotasks()

    assert.equal(harness.deliveredFiles.length, 1)
    assert.equal(harness.deliveredFiles[0].length, 1)
    const attachedContent = await harness.deliveredFiles[0][0].text()
    assert.equal(attachedContent.includes(githubSecret), false, 'attached file must not contain raw GitHub token')
    assert.equal(attachedContent.includes(awsSecret), false, 'attached file must not contain raw AWS key')
    assert.match(attachedContent, /\[REDACTED:[^\]]+\]/)

    const confirmHost = harness.doc.getElementById(OVERLAY_HOST_ID)
    const confirmToast = confirmHost?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
    assert.ok(confirmToast, 'confirmation toast should appear after redacted delivery')
    assert.equal(confirmToast.getAttribute('data-kind'), 'success')
    const confirmText =
      confirmToast.children.find((c) => c.getAttribute('class') === 'bc-toast-text')?.textContent ?? ''
    assert.match(confirmText, /已脱敏 2 处敏感密钥/)
    assert.match(confirmText, /1 个附件/)
  })

  it('routes cs:triggerClipboardAsFile through the sticky toast and supports sidepanel open & fallback hint', async () => {
    const githubSecret = 'ghp_A9kL2mN8pQ4rS7tU1vW5xY3zB6cD0eF9gH2j'
    const secretText = `Quick inject log\nGITHUB_TOKEN=${githubSecret}\n`
    const origNavigator = Object.getOwnPropertyDescriptor(globalThis, 'navigator')
    let openSidePanelResponse: any = { ok: true }

    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      writable: true,
      value: {
        clipboard: {
          readText: async () => secretText
        }
      }
    })

    try {
      harness = setupContentHarness({
        settings: {
          excludeSensitiveByDefault: true,
          autoInterceptLongText: true,
          longTextThreshold: 50
        },
        onRuntimeMessage: async (msg) => {
          if (msg?.type === 'bg:openSidePanel') return openSidePanelResponse
          return { ok: true }
        }
      })
      await waitFor(() => harness!.getSettingsReadCount() > 0)
      await flushMicrotasks()

      // 1. Trigger via Alt+Shift+V (cs:triggerClipboardAsFile) -> shows sticky toast
      const res1 = await harness.dispatchRuntimeMessage({ type: 'cs:triggerClipboardAsFile' })
      assert.equal(res1?.ok, false)
      assert.equal(harness.deliveredFiles.length, 0)
      assert.equal(harness.getActiveTimerCount(), 0)

      let toast = harness.doc
        .getElementById(OVERLAY_HOST_ID)
        ?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
      assert.ok(toast)
      let buttons = toast.children.filter((c) => c.tagName === 'BUTTON')
      assert.equal(buttons[1].textContent, '打开侧边栏')

      // Click "打开侧边栏" when browser allows opening -> sends bg:openSidePanel and no fallback toast
      buttons[1].dispatchEvent({ type: 'click', defaultPrevented: false })
      await waitFor(() => harness!.sentMessages.some((m) => m?.type === 'bg:openSidePanel'))
      await flushMicrotasks()
      assert.equal(harness.doc.getElementById(OVERLAY_HOST_ID), null, 'toast should stay closed on successful open')

      // 2. When browser rejects programmatic open (user gesture limit), show toolbar fallback hint
      openSidePanelResponse = { ok: false, error: 'sidePanel.open() may only be called in response to a user gesture.' }
      const res2 = await harness.dispatchRuntimeMessage({ type: 'cs:triggerClipboardAsFile' })
      assert.equal(res2?.ok, false)
      toast = harness.doc
        .getElementById(OVERLAY_HOST_ID)
        ?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
      assert.ok(toast)
      buttons = toast.children.filter((c) => c.tagName === 'BUTTON')
      buttons[1].dispatchEvent({ type: 'click', defaultPrevented: false })
      await waitFor(() => {
        const t = harness!.doc
          .getElementById(OVERLAY_HOST_ID)
          ?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
        const txt = t?.children.find((c) => c.getAttribute('class') === 'bc-toast-text')?.textContent ?? ''
        return txt === SIDE_PANEL_FALLBACK_HINT
      })

      assert.equal(harness.deliveredFiles.length, 0)
    } finally {
      if (origNavigator) {
        Object.defineProperty(globalThis, 'navigator', origNavigator)
      } else {
        delete (globalThis as any).navigator
      }
    }
  })

  it('dismisses sticky secret toast on Escape and close button without attaching any file', async () => {
    const secretText = `${'Context line for dismissal test.\n'.repeat(8)}GITHUB_TOKEN=ghp_A9kL2mN8pQ4rS7tU1vW5xY3zB6cD0eF9gH2j\n`

    harness = setupContentHarness({
      settings: {
        excludeSensitiveByDefault: true,
        autoInterceptLongText: true,
        longTextThreshold: 50
      }
    })
    await waitFor(() => harness!.getSettingsReadCount() > 0)
    await flushMicrotasks()

    // Dismiss via Escape key
    harness.dispatchPaste(makePasteEvent(secretText, harness.editor, true))
    await waitFor(() => harness!.doc.getElementById(OVERLAY_HOST_ID) !== null)
    let toast = harness.doc
      .getElementById(OVERLAY_HOST_ID)
      ?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
    assert.ok(toast)
    const escEvt = {
      type: 'keydown',
      key: 'Escape',
      defaultPrevented: false,
      preventDefault() {
        this.defaultPrevented = true
      },
      stopPropagation() {}
    }
    toast.dispatchEvent(escEvt)
    assert.equal(escEvt.defaultPrevented, true)
    assert.equal(harness.doc.getElementById(OVERLAY_HOST_ID), null, 'Escape should dismiss toast and unmount host')
    assert.equal(harness.deliveredFiles.length, 0)

    // Dismiss via close button
    harness.dispatchPaste(makePasteEvent(secretText, harness.editor, true))
    await waitFor(() => harness!.doc.getElementById(OVERLAY_HOST_ID) !== null)
    toast = harness.doc
      .getElementById(OVERLAY_HOST_ID)
      ?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
    assert.ok(toast)
    const closeBtn = toast.children.find((c) => c.getAttribute('class') === 'bc-close')
    assert.ok(closeBtn)
    closeBtn.dispatchEvent({ type: 'click', defaultPrevented: false })
    assert.equal(harness.doc.getElementById(OVERLAY_HOST_ID), null, 'close button should dismiss toast')
    assert.equal(harness.deliveredFiles.length, 0)

    // Dismiss via replacement by a newer toast -> clicking stale primary button must NOT attach anything
    harness.dispatchPaste(makePasteEvent(secretText, harness.editor, true))
    await waitFor(() => harness!.doc.getElementById(OVERLAY_HOST_ID) !== null)
    toast = harness.doc
      .getElementById(OVERLAY_HOST_ID)
      ?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
    assert.ok(toast)
    const stalePrimaryBtn = toast.children.filter((c) => c.tagName === 'BUTTON')[0]
    assert.equal(stalePrimaryBtn.textContent, '脱敏并附加')

    // Trigger a newer toast (empty clipboard via cs:triggerClipboardAsFile)
    const origNavigator = Object.getOwnPropertyDescriptor(globalThis, 'navigator')
    Object.defineProperty(globalThis, 'navigator', {
      configurable: true,
      writable: true,
      value: { clipboard: { readText: async () => '' } }
    })
    try {
      const emptyRes = await harness.dispatchRuntimeMessage({ type: 'cs:triggerClipboardAsFile' })
      assert.equal(emptyRes?.ok, false)
    } finally {
      if (origNavigator) {
        Object.defineProperty(globalThis, 'navigator', origNavigator)
      } else {
        delete (globalThis as any).navigator
      }
    }

    // Even if a stale button reference is clicked after replacement, pending secret text was already cleared
    stalePrimaryBtn.dispatchEvent({ type: 'click', defaultPrevented: false })
    await flushMicrotasks()
    assert.equal(harness.deliveredFiles.length, 0)
  })

  it('dismisses sticky secret toast when Escape is pressed on document while focus remains in the AI editor', async () => {
    const secretText = `${'Editor focused dismissal test.\n'.repeat(8)}GITHUB_TOKEN=ghp_A9kL2mN8pQ4rS7tU1vW5xY3zB6cD0eF9gH2j\n`

    harness = setupContentHarness({
      settings: {
        excludeSensitiveByDefault: true,
        autoInterceptLongText: true,
        longTextThreshold: 50
      }
    })
    await waitFor(() => harness!.getSettingsReadCount() > 0)
    await flushMicrotasks()

    // Focus stays in the AI editor textarea
    harness.editor.focus()
    assert.equal(harness.doc.activeElement, harness.editor)

    harness.dispatchPaste(makePasteEvent(secretText, harness.editor, true))
    await waitFor(() => harness!.doc.getElementById(OVERLAY_HOST_ID) !== null)
    const toast = harness.doc
      .getElementById(OVERLAY_HOST_ID)
      ?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
    assert.ok(toast)
    const stalePrimaryBtn = toast.children.filter((c) => c.tagName === 'BUTTON')[0]

    // Normal typing & IME Escape do not dismiss toast
    harness.doc.dispatchEvent({ type: 'keydown', key: 'Enter', defaultPrevented: false })
    harness.doc.dispatchEvent({ type: 'keydown', key: 'Escape', isComposing: true, defaultPrevented: false })
    assert.ok(harness.doc.getElementById(OVERLAY_HOST_ID))

    // Plain Escape on document dismisses sticky toast and clears pending secret text
    harness.doc.dispatchEvent({ type: 'keydown', key: 'Escape', defaultPrevented: false })
    assert.equal(harness.doc.getElementById(OVERLAY_HOST_ID), null)

    // Clicking stale button after Escape dismissal must not attach anything
    stalePrimaryBtn.dispatchEvent({ type: 'click', defaultPrevented: false })
    await flushMicrotasks()
    assert.equal(harness.deliveredFiles.length, 0)
  })

  it('aborts redacted injection and shows error toast when post-redaction rescan still detects secrets', async () => {
    const nestedPem = [
      'Log header '.repeat(10),
      '-----BEGIN PRIVATE KEY-----',
      '-----BEGIN PRIVATE KEY-----',
      'MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC',
      '-----END PRIVATE KEY-----',
      '-----END PRIVATE KEY-----'
    ].join('\n')

    harness = setupContentHarness({
      settings: {
        excludeSensitiveByDefault: true,
        autoInterceptLongText: true,
        longTextThreshold: 50
      }
    })
    await waitFor(() => harness!.getSettingsReadCount() > 0)
    await flushMicrotasks()

    harness.dispatchPaste(makePasteEvent(nestedPem, harness.editor, true))
    await waitFor(() => harness!.doc.getElementById(OVERLAY_HOST_ID) !== null)
    const toast = harness.doc
      .getElementById(OVERLAY_HOST_ID)
      ?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
    assert.ok(toast)
    const primaryBtn = toast.children.filter((c) => c.tagName === 'BUTTON')[0]
    assert.equal(primaryBtn.textContent, '脱敏并附加')

    primaryBtn.dispatchEvent({ type: 'click', defaultPrevented: false })
    await waitFor(() => {
      const t = harness!.doc
        .getElementById(OVERLAY_HOST_ID)
        ?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
      const txt = t?.children.find((c) => c.getAttribute('class') === 'bc-toast-text')?.textContent ?? ''
      return txt.includes('脱敏复检仍检测到')
    })

    assert.equal(harness.deliveredFiles.length, 0, 'residual secret text must never be attached')
    const errToast = harness.doc
      .getElementById(OVERLAY_HOST_ID)
      ?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
    assert.equal(errToast?.getAttribute('data-kind'), 'error')
  })

  it('guards 脱敏并附加 against busy delivery race so clicking while another upload is in flight does not trigger Busy or dismiss the sticky toast', async () => {
    const githubSecret = 'ghp_A9kL2mN8pQ4rS7tU1vW5xY3zB6cD0eF9gH2j'
    const secretText = `${'Busy race test payload.\n'.repeat(8)}GITHUB_TOKEN=${githubSecret}\n`

    harness = setupContentHarness({
      settings: {
        excludeSensitiveByDefault: true,
        autoInterceptLongText: true,
        longTextThreshold: 50
      }
    })
    await waitFor(() => harness!.getSettingsReadCount() > 0)
    await flushMicrotasks()

    // 1. Trigger sticky secret-blocked toast first
    harness.dispatchPaste(makePasteEvent(secretText, harness.editor, true))
    await waitFor(() => harness!.doc.getElementById(OVERLAY_HOST_ID) !== null)
    const toast = harness.doc
      .getElementById(OVERLAY_HOST_ID)
      ?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
    assert.ok(toast)
    const redactBtn = toast.children.filter((c) => c.tagName === 'BUTTON')[0]
    assert.equal(redactBtn.textContent, '脱敏并附加')

    // 2. Start an in-flight cs:injectFiles call and pause storage.local.get so busy === true
    const storageLocal = (globalThis as any).chrome.storage.local
    const origGet = storageLocal.get.bind(storageLocal)
    let releaseBusyGet!: () => void
    const busyGate = new Promise<void>((resolve) => {
      releaseBusyGet = resolve
    })
    let gatedOnce = false
    storageLocal.get = async (key: string) => {
      if (!gatedOnce) {
        gatedOnce = true
        await busyGate
      }
      return origGet(key)
    }

    const inFlightInject = harness.dispatchRuntimeMessage({
      type: 'cs:injectFiles',
      sourceLabel: 'InFlight',
      files: [{ fileName: 'other.txt', mimeType: 'text/plain', dataBase64: Buffer.from('hello').toString('base64') }]
    })
    await flushMicrotasks()

    // 3. Click "脱敏并附加" while busy === true -> sticky secret toast must stay open and must NOT be replaced by a "Busy" toast
    redactBtn.dispatchEvent({ type: 'click', defaultPrevented: false })
    await flushMicrotasks()
    const toastWhileBusy = harness.doc
      .getElementById(OVERLAY_HOST_ID)
      ?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
    assert.ok(toastWhileBusy, 'sticky toast should remain open while busy')
    const toastWhileBusyText =
      toastWhileBusy.children.find((c) => c.getAttribute('class') === 'bc-toast-text')?.textContent ?? ''
    assert.match(toastWhileBusyText, /检测到纯文本包含 1 处敏感密钥/)
    assert.equal(toastWhileBusyText.includes('正在处理上一批附件'), false)
    assert.equal(harness.deliveredFiles.length, 0)

    // 4. Finish the in-flight delivery (busy becomes false)
    releaseBusyGet()
    const inFlightRes = await inFlightInject
    assert.equal(inFlightRes?.ok, true)
    assert.equal(harness.deliveredFiles.length, 1)

    // 5. Once idle, triggering and clicking "脱敏并附加" delivers the redacted file cleanly
    harness.dispatchPaste(makePasteEvent(secretText, harness.editor, true))
    await waitFor(() => {
      const t = harness!.doc
        .getElementById(OVERLAY_HOST_ID)
        ?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
      const txt = t?.children.find((c) => c.getAttribute('class') === 'bc-toast-text')?.textContent ?? ''
      return txt.includes('检测到纯文本包含 1 处敏感密钥')
    })
    const freshToast = harness.doc
      .getElementById(OVERLAY_HOST_ID)
      ?.shadowRootRef?.children.find((c) => c.getAttribute('class') === 'bc-toast')
    const freshRedactBtn = freshToast?.children.filter((c) => c.tagName === 'BUTTON')[0]
    assert.ok(freshRedactBtn)
    freshRedactBtn.dispatchEvent({ type: 'click', defaultPrevented: false })
    await waitFor(() => harness!.deliveredFiles.length === 2)
    const attachedContent = await harness.deliveredFiles[1][0].text()
    assert.equal(attachedContent.includes(githubSecret), false)
    assert.match(attachedContent, /\[REDACTED:GITHUB_TOKEN\]/)
  })
})
