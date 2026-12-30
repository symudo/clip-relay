import { lastVisibleMatching, type SiteAdapter } from './types'

const PERPLEXITY_EDITOR_SELECTORS = [
  'div#ask-input[contenteditable="true"]',
  '[data-testid="ask-input"][contenteditable="true"]',
  'div[contenteditable="true"][role="textbox"]',
  'textarea[placeholder*="Ask" i]',
  'textarea[placeholder*="Follow" i]',
  'textarea[data-testid="ask-input"]',
  'form textarea',
  'main textarea'
]

const PERPLEXITY_EXCLUDE =
  'dialog, [role="dialog"], [role="search"], nav, aside, [data-testid="thread-message"], [data-testid^="answer-"], [data-testid="conversation-turn"], .prose'

function perplexityScope(editor: HTMLElement | null): HTMLElement | null {
  if (!editor) return null
  return (
    (editor.closest('form') as HTMLElement | null) ||
    (editor.closest('[data-testid="composer"]') as HTMLElement | null) ||
    (editor.closest('[data-testid="ask-input-container"]') as HTMLElement | null) ||
    (editor.closest('[class*="composer" i]') as HTMLElement | null) ||
    (editor.closest('[class*="input-container" i]') as HTMLElement | null) ||
    editor.parentElement
  )
}

export const perplexityAdapter: SiteAdapter = {
  id: 'perplexity',
  displayName: 'Perplexity',
  matchesHost: (host) => host === 'perplexity.ai' || host.endsWith('.perplexity.ai'),
  defaultOrder: ['input', 'paste', 'drop'],
  findEditor: (doc = document) => lastVisibleMatching(PERPLEXITY_EDITOR_SELECTORS, PERPLEXITY_EXCLUDE, doc),
  findDropTarget: (editor) => perplexityScope(editor) || editor,
  findUploadScope: (editor, doc = document) =>
    perplexityScope(editor) || (doc.querySelector('form') as HTMLElement | null) || doc.body,
  attachmentPreviewSelectors: [
    '[data-testid*="attachment"]',
    '[data-testid*="file-preview"]',
    '[data-testid*="file-chip"]',
    '[class*="attachment" i]',
    '[class*="file-chip" i]',
    'button[aria-label*="Remove"]',
    'button[aria-label*="移除"]'
  ],
  progressSelectors: [
    '[role="progressbar"]',
    'svg.animate-spin',
    '[data-testid*="upload-progress"]',
    '[aria-busy="true"]'
  ]
}
