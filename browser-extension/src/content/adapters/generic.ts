import { lastVisibleMatching, type SiteAdapter } from './types'

const GENERIC_EDITOR_SELECTORS = [
  'div.ProseMirror[contenteditable="true"]',
  'div[contenteditable="true"][role="textbox"]',
  'div[contenteditable="true"]',
  'form textarea',
  'main textarea',
  'textarea'
]

export const genericAdapter: SiteAdapter = {
  id: 'generic',
  displayName: '通用网页',
  matchesHost: () => true,
  defaultOrder: ['input', 'paste', 'drop'],
  findEditor: (doc = document) => lastVisibleMatching(GENERIC_EDITOR_SELECTORS, 'dialog, [role="dialog"]', doc),
  findDropTarget: (editor, doc = document) => (editor?.closest('form') as HTMLElement | null) || editor || doc.body,
  findUploadScope: (editor, doc = document) =>
    (editor?.closest('form') as HTMLElement | null) || editor?.parentElement || doc.body,
  attachmentPreviewSelectors: [
    '[data-testid*="attachment"]',
    '[data-testid*="file"]',
    '[class*="attachment" i]',
    '[class*="file-chip" i]'
  ],
  progressSelectors: ['[role="progressbar"]']
}
