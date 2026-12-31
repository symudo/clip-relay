import * as assert from 'node:assert/strict'
import { afterEach, beforeEach, describe, it } from 'node:test'
import type { SiteAdapter } from '../browser-extension/src/content/adapters/types'
import { deliverFilesToPage, deliverFileToPage } from '../browser-extension/src/content/delivery'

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

class FakeHTMLInputElement {}

const activeObservers = new Set<FakeMutationObserver>()

class FakeMutationObserver {
  private target: FakeElement | null = null

  constructor(private readonly callback: (records: MutationRecord[]) => void) {}

  public observe(target: FakeElement): void {
    this.target = target
    activeObservers.add(this)
  }

  public disconnect(): void {
    this.target = null
    activeObservers.delete(this)
  }

  public notifyAdded(parent: FakeElement, added: FakeElement): void {
    if (!this.target?.contains(parent)) return
    const record = {
      type: 'childList',
      target: parent,
      addedNodes: [added],
      removedNodes: [],
      attributeName: null
    } as unknown as MutationRecord
    this.callback([record])
  }
}

class FakeElement {
  public readonly nodeType = 1
  public readonly tagName: string
  public id = ''
  public parentNode: FakeElement | null = null
  public parentElement: FakeElement | null = null
  public children: FakeElement[] = []
  public ownerDocument!: FakeDocument
  public disabled = false
  public multiple = false
  public accept = ''
  public webkitdirectory = false
  public files: File[] = []
  private readonly attrs = new Map<string, string>()
  private readonly listeners = new Map<string, Array<(evt: Event) => void>>()

  constructor(tag: string, ownerDocument: FakeDocument) {
    this.tagName = tag.toUpperCase()
    this.ownerDocument = ownerDocument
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
    this.attrs.set(name, value)
  }

  public getAttribute(name: string): string | null {
    return this.attrs.get(name) ?? null
  }

  public hasAttribute(name: string): boolean {
    return this.attrs.has(name)
  }

  public focus(): void {}

  public appendChild(child: FakeElement): FakeElement {
    child.parentNode = this
    child.parentElement = this
    child.ownerDocument = this.ownerDocument
    this.children.push(child)
    for (const obs of Array.from(activeObservers)) {
      obs.notifyAdded(this, child)
    }
    return child
  }

  public contains(node: unknown): boolean {
    let cur = node as FakeElement | null
    while (cur) {
      if (cur === this) return true
      cur = cur.parentNode
    }
    return false
  }

  public matches(selector: string): boolean {
    const parts = selector
      .split(',')
      .map((s) => s.trim())
      .filter(Boolean)
    return parts.some((part) => {
      if (part === 'input[type="file"]') {
        return this.tagName === 'INPUT' && this.getAttribute('type') === 'file'
      }
      const attrExact = part.match(/^\[([a-zA-Z0-9_-]+)="([^"]+)"\]$/)
      if (attrExact) {
        return this.getAttribute(attrExact[1]) === attrExact[2]
      }
      const attrContains = part.match(/^\[([a-zA-Z0-9_-]+)\*="([^"]+)"(?:\s+i)?\]$/)
      if (attrContains) {
        const val = this.getAttribute(attrContains[1])
        return val ? val.toLowerCase().includes(attrContains[2].toLowerCase()) : false
      }
      if (part.startsWith('#')) {
        return this.id === part.slice(1)
      }
      return false
    })
  }

  public closest(selector: string): FakeElement | null {
    let cur: FakeElement | null = this
    while (cur) {
      if (cur.matches(selector)) return cur
      cur = cur.parentNode
    }
    return null
  }

  public querySelectorAll(selector: string): FakeElement[] {
    const out: FakeElement[] = []
    const walk = (node: FakeElement) => {
      for (const child of node.children) {
        if (child.matches(selector)) out.push(child)
        walk(child)
      }
    }
    walk(this)
    return out
  }

  public addEventListener(type: string, listener: (evt: Event) => void): void {
    const list = this.listeners.get(type) ?? []
    list.push(listener)
    this.listeners.set(type, list)
  }

  public dispatchEvent(event: Event): boolean {
    const list = this.listeners.get(event.type) ?? []
    for (const fn of list) {
      fn(event)
    }
    return !event.defaultPrevented
  }
}

class FakeDocument {
  public readonly body: FakeElement

  constructor() {
    this.body = new FakeElement('body', this)
  }

  public createElement(tag: string): FakeElement {
    return new FakeElement(tag, this)
  }

  public querySelectorAll(selector: string): FakeElement[] {
    return this.body.querySelectorAll(selector)
  }

  public createTreeWalker(): { nextNode: () => null } {
    return { nextNode: () => null }
  }
}

interface GlobalBackup {
  key: string
  hadOwn: boolean
  descriptor: PropertyDescriptor | undefined
}

const STUB_KEYS = ['DataTransfer', 'MutationObserver', 'ClipboardEvent', 'HTMLInputElement', 'NodeFilter'] as const

function installGlobalStubs(): GlobalBackup[] {
  const backups: GlobalBackup[] = STUB_KEYS.map((key) => ({
    key,
    hadOwn: Object.hasOwn(globalThis, key),
    descriptor: Object.getOwnPropertyDescriptor(globalThis, key)
  }))

  Object.defineProperty(globalThis, 'DataTransfer', { value: FakeDataTransfer, configurable: true, writable: true })
  Object.defineProperty(globalThis, 'MutationObserver', {
    value: FakeMutationObserver,
    configurable: true,
    writable: true
  })
  Object.defineProperty(globalThis, 'ClipboardEvent', {
    value: FakeClipboardEvent,
    configurable: true,
    writable: true
  })
  Object.defineProperty(globalThis, 'HTMLInputElement', {
    value: FakeHTMLInputElement,
    configurable: true,
    writable: true
  })
  Object.defineProperty(globalThis, 'NodeFilter', {
    value: {
      SHOW_ELEMENT: 1,
      SHOW_TEXT: 4,
      FILTER_ACCEPT: 1,
      FILTER_REJECT: 2,
      FILTER_SKIP: 3
    },
    configurable: true,
    writable: true
  })

  return backups
}

function restoreGlobalStubs(backups: GlobalBackup[]): void {
  activeObservers.clear()
  for (const { key, hadOwn, descriptor } of backups) {
    if (hadOwn && descriptor) {
      Object.defineProperty(globalThis, key, descriptor)
    } else {
      delete (globalThis as Record<string, unknown>)[key]
    }
  }
}

function createHarness() {
  const doc = new FakeDocument()
  const scope = doc.body

  const fileInput = doc.createElement('input')
  fileInput.setAttribute('type', 'file')
  fileInput.multiple = true
  scope.appendChild(fileInput)

  const composer = doc.createElement('div')
  composer.setAttribute('contenteditable', 'true')
  scope.appendChild(composer)

  let inputChangeCount = 0
  let pasteCount = 0
  const pastedNames: string[] = []

  fileInput.addEventListener('change', () => {
    inputChangeCount++
  })

  composer.addEventListener('paste', (evt) => {
    pasteCount++
    const clipEvt = evt as FakeClipboardEvent
    const pastedFile = clipEvt.clipboardData?.files[0]
    if (pastedFile) {
      pastedNames.push(pastedFile.name)
      const chip = doc.createElement('div')
      chip.setAttribute('data-testid', 'attachment')
      chip.setAttribute('title', pastedFile.name)
      scope.appendChild(chip)
    }
  })

  const adapter: SiteAdapter = {
    id: 'stub-chat',
    displayName: 'StubChat',
    matchesHost: () => true,
    defaultOrder: ['input', 'paste', 'drop'],
    findEditor: () => composer as unknown as HTMLElement,
    findDropTarget: () => composer as unknown as HTMLElement,
    findUploadScope: () => scope as unknown as HTMLElement,
    attachmentPreviewSelectors: ['[data-testid="attachment"]'],
    progressSelectors: []
  }

  return {
    doc: doc as unknown as Document,
    adapter,
    getInputChangeCount: () => inputChangeCount,
    getPasteCount: () => pasteCount,
    pastedNames
  }
}

describe('Content script delivery fallback deduplication', () => {
  let backups: GlobalBackup[] = []

  beforeEach(() => {
    backups = installGlobalStubs()
  })

  afterEach(() => {
    restoreGlobalStubs(backups)
  })

  it('excludes input channel during sequential fallback after unconfirmed batch input and completes via paste', async () => {
    const harness = createHarness()
    const fileA = new File(['alpha content'], 'alpha.txt', { type: 'text/plain' })
    const fileB = new File(['beta content'], 'beta.txt', { type: 'text/plain' })

    const result = await deliverFilesToPage({
      adapter: harness.adapter,
      files: [fileA, fileB],
      uploadMode: 'auto',
      preferredChannel: 'input',
      verifyTimeoutMs: 20,
      doc: harness.doc
    })

    assert.equal(harness.getInputChangeCount(), 1, 'batch input should fire change only once and not retry per file')
    assert.equal(harness.getPasteCount(), 2, 'both files should be delivered via paste fallback')
    assert.deepEqual(harness.pastedNames, ['alpha.txt', 'beta.txt'])
    assert.equal(result.ok, true)
    assert.equal(result.strategy, 'paste')
    assert.equal(result.injectedCount, 2)
    assert.equal(result.failedCount, 0)
  })

  it('returns ok: false with a non-empty error when uploadMode channel is excluded', async () => {
    const harness = createHarness()
    const file = new File(['only file'], 'only.txt', { type: 'text/plain' })

    const result = await deliverFileToPage({
      adapter: harness.adapter,
      file,
      uploadMode: 'input',
      excludeChannels: ['input'],
      verifyTimeoutMs: 20,
      doc: harness.doc
    })

    assert.equal(result.ok, false)
    assert.equal(typeof result.error, 'string')
    assert.ok((result.error ?? '').trim().length > 0, 'error message should be non-empty')
    assert.equal(harness.getInputChangeCount(), 0, 'excluded input channel should never dispatch change')
  })

  it('skips excluded preferredChannel in auto mode and succeeds on the next channel', async () => {
    const harness = createHarness()
    const file = new File(['single file'], 'single.txt', { type: 'text/plain' })

    const result = await deliverFileToPage({
      adapter: harness.adapter,
      file,
      uploadMode: 'auto',
      preferredChannel: 'input',
      excludeChannels: ['input'],
      verifyTimeoutMs: 20,
      doc: harness.doc
    })

    assert.equal(result.ok, true)
    assert.equal(result.strategy, 'paste')
    assert.equal(harness.getInputChangeCount(), 0)
    assert.equal(harness.getPasteCount(), 1)
  })
})
