import assert from 'node:assert/strict'
import fs from 'node:fs'
import path from 'node:path'
import { describe, it } from 'node:test'
import { LazyOverlay } from '../browser-extension/src/content/overlay'
import type { BgNativeExportResponse, BgPushArchivePartResponse } from '../browser-extension/src/shared/messages'
import {
  buildDeliveryErrorActions,
  buildSecretBlockedActions,
  downloadFilesLocally,
  formatSecretBlockedToastMessage,
  getDownloadActionLabel,
  reconstructNativeExportRecoveryPayload,
  reconstructQuickInjectRecoveryPayload,
  type SecretBlockedPayload,
  SidepanelRecoveryState,
  shouldShowArchiveInjectFallbackToast,
  verifyPlainTextRedaction
} from '../browser-extension/src/shared/recovery'
import { DEFAULT_SETTINGS } from '../browser-extension/src/shared/settings'
import { base64ToBytes, bytesToBase64 } from '../protocol/ts/archiveEnvelope'
import { buildZipArchive } from '../protocol/ts/zipBuilder'
import { readSidepanelProductionSources } from './helpers/sidepanelSources'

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
          { label: '重试', primary: true, onClick: () => events.push('retry') },
          { label: '下载 .zip', onClick: () => events.push('download') }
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
      assert.equal(buttons.length, 3, 'should render 重试, 下载 .zip, and close button')
      assert.equal(buttons[0].textContent, '重试')
      assert.equal(buttons[0].getAttribute('data-primary'), '1')
      assert.equal(buttons[1].textContent, '下载 .zip')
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

  it('renders single-action success toast with auto-dismiss and an accessible close button', () => {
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
      assert.equal(buttons.length, 2, 'actionable toast should render its action button and .bc-close')
      assert.equal(buttons[0].textContent, '改贴原文')
      assert.equal(buttons[1].getAttribute('class'), 'bc-close')
      assert.equal(buttons[1].getAttribute('aria-label'), '关闭')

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
  it('labels archive payloads as 下载 .zip and non-zip payloads as 下载', () => {
    assert.equal(getDownloadActionLabel([{ fileName: 'bundle.zip', mimeType: 'application/zip' }]), '下载 .zip')
    assert.equal(
      getDownloadActionLabel([
        { name: 'part1.zip', type: 'application/zip' },
        { name: 'part2.zip', type: 'application/zip' }
      ]),
      '下载 .zip'
    )
    assert.equal(getDownloadActionLabel([{ fileName: 'bundle.md', mimeType: 'text/markdown' }]), '下载')
    assert.equal(
      getDownloadActionLabel([
        { fileName: 'bundle.md', mimeType: 'text/markdown' },
        { fileName: 'screenshot.png', mimeType: 'image/png' }
      ]),
      '下载'
    )
    assert.equal(getDownloadActionLabel([]), '下载')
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
    assert.equal(actions[0].label, '重试')
    assert.equal(actions[0].primary, true)
    assert.equal(actions[1].label, '下载 .zip')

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

  it('formats secret-blocked toast messages with up to three rule names and clears buffered text on actions', () => {
    const msg = formatSecretBlockedToastMessage(4, ['GitHub PAT', 'AWS Access Key', 'OpenAI API Key', 'Slack Token'])
    assert.equal(msg, '⚠️ 检测到纯文本包含 4 处敏感密钥（GitHub PAT, AWS Access Key, OpenAI API Key），已拦截自动注入')
    assert.equal(msg.includes('Slack Token'), false)

    let busy = true
    let pending: SecretBlockedPayload | null = { text: 'SECRET=ghp_xxx', customName: 'log.txt', matchCount: 1 }
    const redactedPayloads: SecretBlockedPayload[] = []
    let sidePanelCalls = 0

    const actions = buildSecretBlockedActions({
      isBusy: () => busy,
      takePendingSecret: () => {
        const cur = pending
        pending = null
        return cur
      },
      clearPendingSecret: () => {
        pending = null
      },
      onRedactAndAttach: (payload) => redactedPayloads.push(payload),
      onOpenSidePanel: () => {
        sidePanelCalls += 1
      }
    })

    assert.equal(actions.length, 2)
    assert.equal(actions[0].label, '脱敏并附加')
    assert.equal(actions[0].primary, true)
    assert.equal(actions[1].label, '打开侧边栏')
    assert.equal(actions[1].primary, undefined)

    // While busy is true, primary action must not consume pending payload or trigger delivery
    assert.equal(actions[0].canClick?.(), false)
    actions[0].onClick()
    assert.equal(redactedPayloads.length, 0)
    assert.ok(pending !== null, 'pending secret payload must remain intact while busy')

    // Once busy is false, primary action consumes pending payload once and is idempotent if clicked again
    busy = false
    assert.equal(actions[0].canClick?.(), true)
    actions[0].onClick()
    assert.equal(redactedPayloads.length, 1)
    assert.equal(redactedPayloads[0].customName, 'log.txt')
    assert.equal(pending, null)
    actions[0].onClick()
    assert.equal(redactedPayloads.length, 1)

    // Secondary action clears pending payload and invokes onOpenSidePanel
    pending = { text: 'SECRET=ghp_yyy', customName: '', matchCount: 1 }
    actions[1].onClick()
    assert.equal(pending, null)
    assert.equal(sidePanelCalls, 1)
  })

  it('verifyPlainTextRedaction aborts on zero redactions and on residual secrets after post-redaction rescan', () => {
    const githubSecret = 'ghp_A9kL2mN8pQ4rS7tU1vW5xY3zB6cD0eF9gH2j'

    // 1. Happy path: secret is redacted and rescan is clean
    const okRes = verifyPlainTextRedaction(`GITHUB_TOKEN=${githubSecret}`)
    assert.equal(okRes.ok, true)
    if (okRes.ok) {
      assert.equal(okRes.matchCount, 1)
      assert.equal(okRes.redactedText.includes(githubSecret), false)
      assert.match(okRes.redactedText, /\[REDACTED:GITHUB_TOKEN\]/)
    }

    // 2. Zero-redacted guard: if redactor reports matchCount === 0, abort and never pass raw text through
    const zeroRes = verifyPlainTextRedaction(`GITHUB_TOKEN=${githubSecret}`, (raw) => ({
      redactedText: raw,
      matchCount: 0,
      rules: []
    }))
    assert.equal(zeroRes.ok, false)
    if (!zeroRes.ok) {
      assert.equal(zeroRes.reason, 'zero_redacted')
      assert.match(zeroRes.errorMessage, /自动脱敏未生效/)
    }

    // 3. Residual-secret rescan guard: nested PEM key leaves an outer PEM block after first-pass redaction
    const nestedPem = [
      '-----BEGIN PRIVATE KEY-----',
      '-----BEGIN PRIVATE KEY-----',
      'MIIEvQIBADANBgkqhkiG9w0BAQEFAASCBKcwggSjAgEAAoIBAQC',
      '-----END PRIVATE KEY-----',
      '-----END PRIVATE KEY-----'
    ].join('\n')
    const residualRes = verifyPlainTextRedaction(nestedPem)
    assert.equal(residualRes.ok, false)
    if (!residualRes.ok) {
      assert.equal(residualRes.reason, 'residual_secrets')
      assert.equal(residualRes.residualCount, 1)
      assert.deepEqual(residualRes.residualRules, ['PRIVATE_KEY_BLOCK'])
      assert.match(residualRes.errorMessage, /脱敏复检仍检测到 1 处敏感密钥/)
    }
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

describe('Content archive fallback toast guard', () => {
  it('preserves persistent recovery toast when deliverFilesWithFeedback has active pendingFailedDelivery', () => {
    const dom = installFakeDom()
    const origSetTimeout = globalThis.setTimeout
    const scheduledTimers: Array<{ delay: number; fn: () => void }> = []
    ;(globalThis as any).setTimeout = (fn: () => void, delay = 0) => {
      scheduledTimers.push({ delay, fn })
      return scheduledTimers.length
    }

    try {
      const overlay = new LazyOverlay()
      const zipFile = new File([new Uint8Array([80, 75, 5, 6])], 'repo.zip', { type: 'application/zip' })
      let pendingFailedDelivery: { files: File[]; label: string } | null = { files: [zipFile], label: 'ZIP' }

      const actions = buildDeliveryErrorActions({
        isBusy: () => false,
        takeFailedPayload: () => {
          const cur = pendingFailedDelivery
          pendingFailedDelivery = null
          return cur
        },
        onRetry: () => {},
        onDownload: () => {},
        files: [zipFile]
      })

      overlay.showToast('⚠️ 未能挂载附件', 'error', 0, actions, () => {
        pendingFailedDelivery = null
      })

      const failedInjectResult = { ok: false, error: '未能挂载附件' }
      assert.equal(shouldShowArchiveInjectFallbackToast(failedInjectResult, pendingFailedDelivery !== null), false)

      // Guard prevents calling showToast again, so persistent buttons & pending payload stay intact
      if (shouldShowArchiveInjectFallbackToast(failedInjectResult, pendingFailedDelivery !== null)) {
        overlay.showToast(`⚠️ ${failedInjectResult.error}`, 'error', 3600)
      }

      assert.notEqual(pendingFailedDelivery, null, 'pendingFailedDelivery must stay populated')
      assert.equal(scheduledTimers.length, 0, 'persistent toast must not be replaced by a timed toast')
      const shadow = dom.getShadow()!
      const toast = shadow.children.find((c) => c.getAttribute('class') === 'bc-toast')!
      const buttons = toast.children.filter((c) => c.tagName === 'button')
      assert.equal(buttons.length, 3)
      assert.equal(buttons[0].textContent, '重试')
      assert.equal(buttons[1].textContent, '下载 .zip')
    } finally {
      ;(globalThis as any).setTimeout = origSetTimeout
      dom.restore()
    }
  })

  it('shows plain fallback error toast when no active failed delivery exists', () => {
    assert.equal(shouldShowArchiveInjectFallbackToast({ ok: false, error: '受保护页面' }, false), true)
    assert.equal(shouldShowArchiveInjectFallbackToast({ ok: true }, false), false)
    assert.equal(shouldShowArchiveInjectFallbackToast(undefined, false), false)
  })
})

describe('Sidepanel recovery payload reconstruction for quick-inject & Local Library', () => {
  it('reconstructs quick-inject ZIP payload (inline & chunked) and clears state on success', async () => {
    const zip = await buildZipArchive([
      { relativePath: 'src/index.ts', content: new TextEncoder().encode('export const ok = 1\n') }
    ])
    const state = new SidepanelRecoveryState()

    const inlineRes: BgPushArchivePartResponse = {
      ok: true,
      complete: true,
      intent: 'quick_inject',
      progress: {
        id: 'arc-1',
        name: 'demo.zip',
        receivedParts: [1],
        total: 1,
        rawSize: zip.bytes.byteLength,
        sha256: 'abc',
        updatedAt: Date.now(),
        intent: 'quick_inject',
        restoreMode: 'zip'
      },
      zipBase64: bytesToBase64(zip.bytes),
      totalBytes: zip.bytes.byteLength,
      injectResult: { ok: false, summary: '完整目录树 ZIP (1 文件)', error: '当前标签页受保护' }
    }

    const inlinePayload = await reconstructQuickInjectRecoveryPayload(inlineRes, DEFAULT_SETTINGS, async (r) =>
      base64ToBytes(r.zipBase64!)
    )
    assert.ok(inlinePayload)
    assert.equal(inlinePayload.attachments.length, 1)
    assert.equal(inlinePayload.attachments[0].fileName, 'demo.zip')
    assert.equal(getDownloadActionLabel(inlinePayload.attachments), '下载 .zip')

    state.set(inlinePayload)
    assert.equal(state.get()?.attachments.length, 1)

    // Chunked transfer fallback (e.g., >16 MiB archive)
    const chunkedRes: BgPushArchivePartResponse = {
      ...inlineRes,
      zipBase64: undefined,
      downloadToken: 'qi_token_1',
      totalChunks: 2,
      progress: { ...inlineRes.progress!, restoreMode: 'hybrid_md' }
    }
    const chunkedPayload = await reconstructQuickInjectRecoveryPayload(chunkedRes, DEFAULT_SETTINGS, async (r) => {
      assert.equal(r.downloadToken, 'qi_token_1')
      return zip.bytes
    })
    assert.ok(chunkedPayload)
    assert.equal(chunkedPayload.attachments.length, 1)
    assert.ok(chunkedPayload.attachments[0].fileName.endsWith('.md'))
    assert.equal(getDownloadActionLabel(chunkedPayload.attachments), '下载')

    // Clearing recovery bar on subsequent success
    state.clear()
    assert.equal(state.get(), null)

    // Missing payload returns null gracefully
    const noPayloadRes: BgPushArchivePartResponse = {
      ok: true,
      complete: true,
      intent: 'quick_inject',
      injectResult: { ok: false, error: '失败' }
    }
    const empty = await reconstructQuickInjectRecoveryPayload(noPayloadRes, DEFAULT_SETTINGS, async () => zip.bytes)
    assert.equal(empty, null)
  })

  it('reconstructs Local Library recovery payloads for plain-text and ZIP failures', async () => {
    const state = new SidepanelRecoveryState()

    // Plain-text Local Library failure
    const plainRes: BgNativeExportResponse = {
      ok: true,
      intent: 'inject',
      archiveName: 'notes',
      isPlainText: true,
      text: 'Hello ClipRelay recovery',
      totalBytes: 24,
      injectResult: { ok: false, error: '当前标签页未接收附件' }
    }
    const plainPayload = await reconstructNativeExportRecoveryPayload(
      plainRes,
      'notes',
      DEFAULT_SETTINGS,
      async () => new Uint8Array()
    )
    assert.ok(plainPayload)
    assert.equal(plainPayload.attachments.length, 1)
    assert.equal(new TextDecoder().decode(plainPayload.attachments[0].bytes), 'Hello ClipRelay recovery')
    assert.equal(getDownloadActionLabel(plainPayload.attachments), '下载')

    state.set(plainPayload)
    assert.equal(state.get(), plainPayload)

    // ZIP Local Library failure
    const zip = await buildZipArchive([
      { relativePath: 'README.md', content: new TextEncoder().encode('# Local Library\n') }
    ])
    const zipRes: BgNativeExportResponse = {
      ok: true,
      intent: 'inject',
      archiveName: 'library-bundle.zip',
      isPlainText: false,
      zipBase64: bytesToBase64(zip.bytes),
      totalBytes: zip.bytes.byteLength,
      injectResult: { ok: false, error: '受保护页面' }
    }
    const zipPayload = await reconstructNativeExportRecoveryPayload(
      zipRes,
      'library-bundle',
      DEFAULT_SETTINGS,
      async (r) => base64ToBytes(r.zipBase64!)
    )
    assert.ok(zipPayload)
    assert.equal(zipPayload.attachments.length, 1)
    assert.equal(zipPayload.attachments[0].fileName, 'library-bundle.zip')
    assert.equal(getDownloadActionLabel(zipPayload.attachments), '下载 .zip')

    state.set(zipPayload)
    assert.equal(state.get(), zipPayload)
    state.clear()
    assert.equal(state.get(), null)
  })

  it('suppresses Local Library recovery payloads when blocked by secret scan', async () => {
    // Top-level blockedBySecretScan without text (standard contract)
    const blockedNoTextRes: BgNativeExportResponse = {
      ok: false,
      intent: 'inject',
      archiveName: 'secrets.txt',
      isPlainText: true,
      blockedBySecretScan: true,
      injectResult: {
        ok: false,
        blockedBySecretScan: true,
        error: '检测到纯文本包含 1 处敏感密钥（OpenAI API Key），已拦截自动注入'
      },
      error: '检测到纯文本包含 1 处敏感密钥（OpenAI API Key），已拦截自动注入'
    }
    const blockedNoTextPayload = await reconstructNativeExportRecoveryPayload(
      blockedNoTextRes,
      'secrets.txt',
      DEFAULT_SETTINGS,
      async () => new Uint8Array()
    )
    assert.equal(blockedNoTextPayload, null)

    // Defense-in-depth: top-level blockedBySecretScan suppresses recovery even if raw text is present
    const blockedWithTextRes: BgNativeExportResponse = {
      ok: false,
      intent: 'inject',
      archiveName: 'secrets.txt',
      isPlainText: true,
      text: 'OPENAI_API_KEY=sk-proj-1234567890abcdefghijklmnop',
      blockedBySecretScan: true,
      injectResult: { ok: false, error: '已拦截自动注入' }
    }
    const blockedWithTextPayload = await reconstructNativeExportRecoveryPayload(
      blockedWithTextRes,
      'secrets.txt',
      DEFAULT_SETTINGS,
      async () => new Uint8Array()
    )
    assert.equal(blockedWithTextPayload, null)

    // Nested injectResult.blockedBySecretScan suppresses recovery for plain-text and ZIP payloads
    let readZipCalled = false
    const nestedPlainRes: BgNativeExportResponse = {
      ok: true,
      intent: 'inject',
      archiveName: 'nested-secret.txt',
      isPlainText: true,
      text: 'ghp_1234567890abcdefghijklmnopqrstuvwxyz',
      injectResult: { ok: false, blockedBySecretScan: true, error: '已拦截自动注入' }
    }
    assert.equal(
      await reconstructNativeExportRecoveryPayload(nestedPlainRes, 'nested-secret.txt', DEFAULT_SETTINGS, async () => {
        readZipCalled = true
        return new Uint8Array()
      }),
      null
    )

    const nestedZipRes: BgNativeExportResponse = {
      ok: true,
      intent: 'inject',
      archiveName: 'nested-secret.zip',
      isPlainText: false,
      zipBase64: bytesToBase64(new Uint8Array([1, 2, 3])),
      injectResult: { ok: false, blockedBySecretScan: true, error: '已拦截自动注入' }
    }
    assert.equal(
      await reconstructNativeExportRecoveryPayload(nestedZipRes, 'nested-secret.zip', DEFAULT_SETTINGS, async () => {
        readZipCalled = true
        return new Uint8Array()
      }),
      null
    )
    assert.equal(readZipCalled, false)

    // Normal non-secret plain-text delivery failure still reconstructs recovery attachments
    const normalFailureRes: BgNativeExportResponse = {
      ok: true,
      intent: 'inject',
      archiveName: 'clean-note',
      isPlainText: true,
      text: 'Normal delivery failure text',
      totalBytes: 28,
      injectResult: { ok: false, error: '当前标签页未接收附件' }
    }
    const normalPayload = await reconstructNativeExportRecoveryPayload(
      normalFailureRes,
      'clean-note',
      DEFAULT_SETTINGS,
      async () => new Uint8Array()
    )
    assert.ok(normalPayload)
    assert.equal(normalPayload.attachments.length, 1)
    assert.equal(new TextDecoder().decode(normalPayload.attachments[0].bytes), 'Normal delivery failure text')
  })

  it('uses localized Simplified Chinese button labels in sidepanel/index.html', () => {
    const htmlPath = path.resolve(process.cwd(), 'browser-extension/src/sidepanel/index.html')
    const html = fs.readFileSync(htmlPath, 'utf8')
    assert.match(html, /id="btn-recovery-retry"[^>]*>重试<\/button>/)
    assert.match(html, /id="btn-recovery-download"[^>]*>下载 \.zip<\/button>/)
  })

  it('passes preScanned=true for local library ZIP recovery so pre-approved archives keep zero-repack fast path', async () => {
    const secretContent = new TextEncoder().encode('GITHUB_TOKEN=ghp_A9kL2mN8pQ4rS7tU1vW5xY3zB6cD0eF9gH2j\n')
    const zip = await buildZipArchive([{ relativePath: 'notes.txt', content: secretContent }])
    const zipBytes = zip.bytes
    const res: BgNativeExportResponse = {
      ok: true,
      intent: 'inject',
      archiveName: 'approved.zip',
      isPlainText: false,
      zipBase64: bytesToBase64(zipBytes),
      injectResult: { ok: false, error: '当前标签页未接收附件' }
    }

    const payload = await reconstructNativeExportRecoveryPayload(
      res,
      'approved.zip',
      { ...DEFAULT_SETTINGS, restoreMode: 'zip', excludeSensitiveByDefault: true },
      async () => zipBytes
    )

    assert.ok(payload, 'recovery payload should be reconstructed with preScanned fast path')
    assert.equal(payload.attachments.length, 1)
    assert.deepEqual(payload.attachments[0].bytes, zipBytes)
  })

  it('resets plainTextController state via setPasteInputValue across all sidepanel sources and preserves paste box when loading library plain text', () => {
    const sidepanelSources = readSidepanelProductionSources()
    assert.ok(sidepanelSources.length > 0, 'expected sidepanel production TypeScript sources')

    const pasteBoxFile = sidepanelSources.find((file) => file.fileName === 'pasteBoxController.ts')
    const localLibraryFile = sidepanelSources.find((file) => file.fileName === 'localLibraryView.ts')
    assert.ok(pasteBoxFile, 'expected pasteBoxController.ts in sidepanel sources')
    assert.ok(localLibraryFile, 'expected localLibraryView.ts in sidepanel sources')

    // Every programmatic overwrite of #bc-paste-input must go through setPasteInputValue (which delegates to plainTextController.setValue)
    assert.match(
      pasteBoxFile.source,
      /function setPasteInputValue\([^)]*value: string\): void \{\s*ctx\.plainTextController\.setValue\(value\)\s*\$<HTMLTextAreaElement>\('bc-paste-input'\)\.value = value/
    )
    for (const { fileName, source } of sidepanelSources) {
      assert.equal(
        source.includes("$<HTMLTextAreaElement>('bc-paste-input').value = ''"),
        false,
        `${fileName} must not directly clear #bc-paste-input without setPasteInputValue`
      )
      assert.equal(
        source.includes("$<HTMLTextAreaElement>('bc-paste-input').value = txt"),
        false,
        `${fileName} must not directly assign txt to #bc-paste-input without setPasteInputValue`
      )
      assert.equal(
        source.includes("$<HTMLTextAreaElement>('bc-paste-input').value = md"),
        false,
        `${fileName} must not directly assign md to #bc-paste-input without setPasteInputValue`
      )
    }

    // Loading plain text from local library into workbench must not route through addPlainTextAsSingleWorkbenchFile
    const libBranchMatch = localLibraryFile.source.match(/if \(res\.isPlainText\) \{[\s\S]{0,600}activateTab\('pack'\)/)
    assert.ok(libBranchMatch, 'expected local library res.isPlainText branch')
    assert.equal(libBranchMatch[0].includes('addPlainTextAsSingleWorkbenchFile'), false)
    assert.match(libBranchMatch[0], /createPlainTextWorkbenchItem\(/)
    assert.match(libBranchMatch[0], /res\.archiveName \|\| item\.title/)
  })
})
