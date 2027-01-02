import type { ActiveTabStatus } from '../shared/messages'

export const $ = <T extends HTMLElement>(id: string): T => document.getElementById(id) as T

export function setStatus(text: string): void {
  $('status-bar').textContent = text
}

export function triggerDownload(bytes: Uint8Array, fileName: string, mimeType: string): void {
  const buf = bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength) as ArrayBuffer
  const blob = new Blob([buf], { type: mimeType || 'application/octet-stream' })
  const url = URL.createObjectURL(blob)
  const a = document.createElement('a')
  a.href = url
  a.download = fileName
  a.click()
  setTimeout(() => URL.revokeObjectURL(url), 30_000)
}

export function needsFocusHandoff(triggerEl: Element | null): boolean {
  const active = document.activeElement
  return active === null || active === document.body || active === triggerEl
}

export function activateTab(tabName: string, onTabActivated?: (tabName: string) => void): void {
  document.querySelectorAll<HTMLButtonElement>('.tabs .tab').forEach((t) => {
    const active = t.dataset.tab === tabName
    t.classList.toggle('active', active)
    if (active) t.setAttribute('aria-current', 'page')
    else t.removeAttribute('aria-current')
  })
  document.querySelectorAll<HTMLElement>('.tab-panel').forEach((p) => {
    p.classList.toggle('active', p.id === `panel-${tabName}`)
  })
  onTabActivated?.(tabName)
}

export function updateSiteStatusUi(status: ActiveTabStatus): void {
  const pill = document.getElementById('site-status')
  const textEl = document.getElementById('site-status-text')
  if (!pill || !textEl) return
  pill.dataset.state = status.state
  textEl.textContent = status.label
  pill.title = status.detail
  pill.setAttribute('aria-label', `${status.label}：${status.detail}`)
}
