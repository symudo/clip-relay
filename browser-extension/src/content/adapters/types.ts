export type DeliveryChannel = 'paste' | 'input' | 'drop'

export interface SiteAdapter {
  id: string
  displayName: string
  matchesHost: (hostname: string) => boolean
  defaultOrder: DeliveryChannel[]
  findEditor: (doc?: Document) => HTMLElement | null
  findDropTarget: (editor: HTMLElement | null, doc?: Document) => HTMLElement | null
  findUploadScope: (editor: HTMLElement | null, doc?: Document) => HTMLElement
  attachmentPreviewSelectors: string[]
  progressSelectors: string[]
  /** Set true for editors (like WorkBuddy) that mount inline attachment chips directly inside the contenteditable editor */
  allowAttachmentSignalsInsideEditor?: boolean
}

export function isVisibleElement(el: Element | null | undefined): el is HTMLElement {
  if (!el || !el.isConnected) return false
  const htmlEl = el as HTMLElement
  if (typeof htmlEl.getBoundingClientRect === 'function') {
    const r = htmlEl.getBoundingClientRect()
    if (r.width <= 0 || r.height <= 0) return false
  }
  try {
    const cs = getComputedStyle(htmlEl)
    if (cs.display === 'none' || cs.visibility === 'hidden' || cs.visibility === 'collapse') return false
    if (Number.parseFloat(cs.opacity) <= 0.01) return false
  } catch {}
  return true
}

export function lastVisibleMatching(
  selectors: string[],
  excludeSelector: string | null = null,
  doc: Document = document
): HTMLElement | null {
  const active = doc.activeElement as HTMLElement | null
  if (
    active &&
    isVisibleElement(active) &&
    !(active as HTMLInputElement).disabled &&
    !(active as HTMLInputElement).readOnly &&
    (!excludeSelector || !active.closest?.(excludeSelector)) &&
    selectors.some((sel) => {
      try {
        return active.matches?.(sel)
      } catch {
        return false
      }
    })
  ) {
    return active
  }

  for (const sel of selectors) {
    let nodes: NodeListOf<Element>
    try {
      nodes = doc.querySelectorAll(sel)
    } catch {
      continue
    }
    for (let i = nodes.length - 1; i >= 0; i--) {
      const node = nodes[i] as HTMLElement
      if ((node as HTMLInputElement).disabled || (node as HTMLInputElement).readOnly) continue
      if (excludeSelector && node.closest?.(excludeSelector)) continue
      if (isVisibleElement(node)) return node
    }
  }
  return null
}
