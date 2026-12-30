import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { describe, it } from 'node:test'
import { LazyOverlay } from '../browser-extension/src/content/overlay'
import {
  buildDeliveryErrorActions,
  downloadFilesLocally,
  getDownloadActionLabel,
  SidepanelRecoveryState
} from '../browser-extension/src/shared/recovery'

class FakeElement {
  public tagName: string
  public id = ''
  public textContent = ''
  public href = ''
  public download = ''
  public style: Record<string, string> = {}
  public attrs = new Map<string, string>()
  public children: FakeElement[] = []
  public parentNode: FakeElement | null = null
  public listeners = new Map<string, Array<() => void>>()
  public shadowRoot: FakeElement | null = null
  public isConnected = false
  public clicked = false

  constructor(tagName: string) {
    this.tagName = tagName.toLowerCase()
  }

  setAttribute(k: string, v: string): void {
    this.attrs.set(k, v)
    if (k === 'id') this.id = v
  }

  getAttribute(k: string): string | null {
    return this.attrs.get(k) ?? null
  }

  appendChild(child: FakeElement): FakeElement {
    child.parentNode = this
    child.isConnected = this.isConnected || this.tagName === 'body' || this.tagName === '#shadow-root'
    this.children.push(child)
    return child
  }

  remove(): void {
    if (this.parentNode) {
      const idx = this.parentNode.children.indexOf(this)
      if (idx >= 0) this.parentNode.children.splice(idx, 1)
      this.parentNode = null
    }
    this.isConnected = false
  }

  attachShadow(_init: { mode: 'open' | 'closed' }): FakeElement {
    const sr = new FakeElement('#shadow-root')
    sr.isConnected = true
    this.shadowRoot = sr
    return sr
  }

  addEventListener(event: string, fn: () => void): void {
    const list = this.listeners.get(event) ?? []
    list.push(fn)
    this.listeners.set(event, list)
  }

  click(): void {
    this.clicked = true
    for (const fn of this.listeners.get('click') ?? []) {
      fn()
    }
  }
}

function installFakeDom() {
  const body = new FakeElement('body')
  body.isConnected = true
  const createdAnchors: FakeElement[] = []
  let lastShadow: FakeElement | null = null

  const origAttach = FakeElement.prototype.attachShadow
  FakeElement.prototype.attachShadow = function (init) {
    const sr = origAttach.call(this, init)
    lastShadow = sr
    return sr
  }

  const fakeDoc = {
    body,
    documentElement: body,
    createElement(tag: string) {
      const el = new FakeElement(tag)
      if (tag.toLowerCase() === 'a') createdAnchors.push(el)
      return el
    },
    getElementById(id: string) {
      return body.children.find((c) => c.id === id) ?? null
    }
  }

  const prevDoc = (globalThis as any).document
  ;(globalThis as any).document = fakeDoc

  return {
    body,
    createdAnchors,
    getShadow: () => lastShadow,
    restore() {
      FakeElement.prototype.attachShadow = origAttach
      ;(globalThis as any).document = prevDoc
    }
  }
}

describe('LazyOverlay.showToast persistent & multi-action behavior', () => {
  it('renders multiple actions in order, skips auto-dismiss when durationMs <= 0, and invokes onDismiss on close', () => {
    const dom = installFakeDom()
    const origSetTimeout = globalThis.setTimeout
    const scheduledTimers: Array<{ delay: number; fn: () => void }> = []
    ;(globalThis as any).setTimeout = (fn: () => void, delay = 0) => {
      scheduledTimers.push({ delay, fn })
      return scheduledTimers.length
    }

    try {
      const overlay = new LazyOverlay()
      const events: string[] = []

      overlay.showToast(
        '⚠️ 页面未接受注入',
        'error',
        0,
        [
          { label: 'Retry', primary: true, onClick: () => events.push('retry') },
          { label: 'Download .zip', onClick: () => events.push('download') }
        ],
        () => events.push('dismissed')
      )

      assert.equal(scheduledTimers.length, 0, 'durationMs <= 0 must not schedule setTimeout')
      const shadow = dom.getShadow()
      assert.ok(shadow, 'shadow root should be mounted')
      const toast = shadow.children.find((c) => c.getAttribute('class') === 'bc-toast')
      assert.ok(toast, 'toast container should be rendered')
      assert.equal(toast.getAttribute('data-kind'), 'error')

      const buttons = toast.children.filter((c) => c.tagName === 'button')
      assert.equal(buttons.length, 3, 'should render Retry, Download .zip, and close button')
      assert.equal(buttons[0].textContent, 'Retry')
      assert.equal(buttons[0].getAttribute('data-primary'), '1')
      assert.equal(buttons[1].textContent, 'Download .zip')
      assert.equal(buttons[1].getAttribute('data-primary'), '0')
      assert.equal(buttons[2].getAttribute('class'), 'bc-close')

      // Clicking close dismisses toast, unmounts host, and fires onDismiss
      buttons[2].click()
      assert.deepEqual(events, ['dismissed'])
      assert.equal(dom.body.children.length, 0, 'overlay host should unmount after close')
    } finally {
      ;(globalThis as any).setTimeout = origSetTimeout
      dom.restore()
    }
  })

  it('preserves single-action success toast behavior with auto-dismiss and no close button', () => {
    const dom = installFakeDom()
    const origSetTimeout = globalThis.setTimeout
    const scheduledTimers: Array<{ delay: number; fn: () => void }> = []
    ;(globalThis as any).setTimeout = (fn: () => void, delay = 0) => {
      scheduledTimers.push({ delay, fn })
      return scheduledTimers.length
    }

    try {
      const overlay = new LazyOverlay()
      let clicked = false
      overlay.showToast('已转为附件', 'success', 3500, {
        label: '改贴原文',
        onClick: () => {
          clicked = true
        }
      })

      assert.equal(scheduledTimers.length, 1)
      assert.equal(scheduledTimers[0].delay, 3500)

      const shadow = dom.getShadow()!
      const toast = shadow.children.find((c) => c.getAttribute('class') === 'bc-toast')!
      const buttons = toast.children.filter((c) => c.tagName === 'button')
      assert.equal(buttons.length, 1, 'non-error timed toast should not render .bc-close')
      assert.equal(buttons[0].textContent, '改贴原文')

      buttons[0].click()
      assert.equal(clicked, true)
      assert.equal(dom.body.children.length, 0, 'clicking action should hide toast and unmount host')
    } finally {
      ;(globalThis as any).setTimeout = origSetTimeout
      dom.restore()
    }
  })

  it('does not invoke onDismiss when an action button is clicked, but invokes previous onDismiss when replaced', () => {
    const dom = installFakeDom()
    const origSetTimeout = globalThis.setTimeout
    ;(globalThis as any).setTimeout = () => 1

    try {
      const overlay = new LazyOverlay()
      const events: string[] = []

      overlay.showToast(
        'Error 1',
        'error',
        0,
        [{ label: 'Retry', primary: true, onClick: () => events.push('retry-1') }],
        () => events.push('dismiss-1')
      )

      // Replacing toast 1 with toast 2 should invoke dismiss-1
      overlay.showToast(
        'Error 2',
        'error',
        0,
        [{ label: 'Retry', primary: true, onClick: () => events.push('retry-2') }],
        () => events.push('dismiss-2')
      )
      assert.deepEqual(events, ['dismiss-1'])

      // Clicking action on toast 2 should run retry-2 without invoking dismiss-2
      const shadow = dom.getShadow()!
      const toast = shadow.children.find((c) => c.getAttribute('class') === 'bc-toast')!
      const retryBtn = toast.children.find((c) => c.textContent === 'Retry')!
      retryBtn.click()
      assert.deepEqual(events, ['dismiss-1', 'retry-2'])
    } finally {
      ;(globalThis as any).setTimeout = origSetTimeout
      dom.restore()
    }
  })
})

describe('Delivery recovery actions & download helpers', () => {
  it('labels archive payloads as Download .zip and non-zip payloads as Download', () => {
    assert.equal(getDownloadActionLabel([{ fileName: 'bundle.zip', mimeType: 'application/zip' }]), 'Download .zip')
    assert.equal(
      getDownloadActionLabel([
        { name: 'part1.zip', type: 'application/zip' },
        { name: 'part2.zip', type: 'application/zip' }
      ]),
      'Download .zip'
    )
    assert.equal(getDownloadActionLabel([{ fileName: 'bundle.md', mimeType: 'text/markdown' }]), 'Download')
    assert.equal(
      getDownloadActionLabel([
        { fileName: 'bundle.md', mimeType: 'text/markdown' },
        { fileName: 'screenshot.png', mimeType: 'image/png' }
      ]),
      'Download'
    )
    assert.equal(getDownloadActionLabel([]), 'Download')
  })

  it('guards Retry against busy re-entry and clears failed payload on retry or download', () => {
    const zipFile = new File([new Uint8Array([1, 2, 3])], 'project.zip', { type: 'application/zip' })
    let busy = true
    let pending: { files: File[]; label: string } | null = { files: [zipFile], label: 'Archive' }
    const retried: Array<{ files: File[]; label: string }> = []
    const downloaded: File[][] = []

    const actions = buildDeliveryErrorActions({
      isBusy: () => busy,
      takeFailedPayload: () => {
        const cur = pending
        pending = null
        return cur
      },
      onRetry: (files, label) => retried.push({ files, label }),
      onDownload: (files) => downloaded.push(files),
      files: [zipFile]
    })

    assert.equal(actions.length, 2)
    assert.equal(actions[0].label, 'Retry')
    assert.equal(actions[0].primary, true)
    assert.equal(actions[1].label, 'Download .zip')

    // While busy is true, Retry must be ignored and payload kept intact
    actions[0].onClick()
    assert.equal(retried.length, 0)
    assert.ok(pending !== null)

    // Once busy is false, Retry consumes payload and invokes onRetry
    busy = false
    actions[0].onClick()
    assert.equal(retried.length, 1)
    assert.equal(retried[0].label, 'Archive')
    assert.equal(pending, null)

    // Re-populate and verify Download consumes payload and invokes onDownload
    pending = { files: [zipFile], label: 'Archive' }
    actions[1].onClick()
    assert.equal(downloaded.length, 1)
    assert.equal(downloaded[0][0].name, 'project.zip')
    assert.equal(pending, null)
  })

  it('downloads files locally via object URLs and revokes them', () => {
    const dom = installFakeDom()
    const origCreate = URL.createObjectURL
    const origRevoke = URL.revokeObjectURL
    const createdUrls: string[] = []
    const revokedUrls: string[] = []
    let seq = 0

    ;(URL as any).createObjectURL = () => {
      const url = `blob:fake-${++seq}`
      createdUrls.push(url)
      return url
    }
    ;(URL as any).revokeObjectURL = (url: string) => {
      revokedUrls.push(url)
    }

    try {
      const f1 = new File(['hello'], 'notes.md', { type: 'text/markdown' })
      const f2 = new File([new Uint8Array([80, 75])], 'code.zip', { type: 'application/zip' })
      downloadFilesLocally([f1, f2], 0)

      assert.deepEqual(createdUrls, ['blob:fake-1', 'blob:fake-2'])
      assert.deepEqual(revokedUrls, ['blob:fake-1', 'blob:fake-2'])
      assert.equal(dom.createdAnchors.length, 2)
      assert.equal(dom.createdAnchors[0].download, 'notes.md')
      assert.equal(dom.createdAnchors[0].clicked, true)
      assert.equal(dom.createdAnchors[1].download, 'code.zip')
      assert.equal(dom.createdAnchors[1].clicked, true)
    } finally {
      ;(URL as any).createObjectURL = origCreate
      ;(URL as any).revokeObjectURL = origRevoke
      dom.restore()
    }
  })
})

describe('SidepanelRecoveryState lifecycle', () => {
  it('stores failed payload and resets on take (download/retry) or clear (success/dismiss)', () => {
    const state = new SidepanelRecoveryState()
    assert.equal(state.get(), null)

    const payload = {
      attachments: [{ fileName: 'bundle.zip', mimeType: 'application/zip', bytes: new Uint8Array([1, 2, 3]) }],
      summary: 'bundle.zip',
      sourceLabel: 'Archive'
    }

    state.set(payload)
    assert.equal(state.get(), payload)

    // take() returns payload and clears internal reference
    const taken = state.take()
    assert.equal(taken, payload)
    assert.equal(state.get(), null)
    assert.equal(state.take(), null)

    // clear() releases reference on success or dismiss
    state.set(payload)
    assert.equal(state.get(), payload)
    state.clear()
    assert.equal(state.get(), null)
  })
})

describe('Sidepanel accessibility markup and contrast tokens', () => {
  const htmlPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/index.html')
  const cssPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/styles.css')

  it('associates programmatic labels with #text-custom-name and #lib-search-input and marks #status-recovery-bar as assertive alert', () => {
    const html = fs.readFileSync(htmlPath, 'utf8')
    assert.match(html, /<label\b[^>]*for="text-custom-name"[^>]*>/)
    assert.match(html, /<label\b[^>]*for="lib-search-input"[^>]*>/)

    const recoveryTag = html.match(/<section\b[^>]*id="status-recovery-bar"[^>]*>/)?.[0]
    assert.ok(recoveryTag, '#status-recovery-bar section should exist')
    assert.match(recoveryTag, /\brole="alert"/)
    assert.match(recoveryTag, /\baria-live="assertive"/)
    assert.match(recoveryTag, /\baria-atomic="true"/)
  })

  it('sizes .recovery-close-btn to at least 24x24px and splits accent/danger tokens for WCAG 2.2 AA contrast', () => {
    const css = fs.readFileSync(cssPath, 'utf8')
    const closeRule = css.match(/\.recovery-close-btn\s*\{([^}]+)\}/)?.[1]
    assert.ok(closeRule, '.recovery-close-btn rule should exist')
    assert.match(closeRule, /min-width:\s*24px/)
    assert.match(closeRule, /min-height:\s*24px/)
    assert.match(closeRule, /display:\s*inline-flex/)
    assert.match(closeRule, /align-items:\s*center/)
    assert.match(closeRule, /justify-content:\s*center/)

    assert.match(css, /--accent-fill:\s*#005ec4/)
    assert.match(css, /--accent-fill:\s*#0060c7/)
    assert.match(css, /--accent-fg:\s*#409cff/)
    assert.match(css, /--switch-off:\s*#8e8e93/)
    assert.match(css, /@media\s*\(prefers-contrast:\s*more\)/)
    assert.match(css, /@media\s*\(forced-colors:\s*active\)/)
  })
})
