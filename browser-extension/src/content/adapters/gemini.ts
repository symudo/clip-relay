import { lastVisibleMatching, type SiteAdapter } from './types'

const GEMINI_EDITOR_SELECTORS = [
  'div.ql-editor[role="textbox"]',
  'rich-textarea div[contenteditable="true"]',
  'div[contenteditable="true"][role="textbox"]'
]

const AISTUDIO_EDITOR_SELECTORS = [
  'ms-prompt-box textarea',
  'ms-prompt-input-wrapper textarea',
  '.prompt-box-container textarea',
  'footer ms-autosize-textarea textarea',
  'textarea[aria-label="Enter a prompt"]',
  'textarea[aria-label="Type something"]',
  'textarea[formcontrolname="promptText"]',
  'ms-prompt-box div[contenteditable="true"]',
  'ms-chunk-input textarea',
  'footer textarea'
]

export const geminiAdapter: SiteAdapter = {
  id: 'gemini',
  displayName: 'Google Gemini',
  matchesHost: (host) => host === 'gemini.google.com' || host.endsWith('.gemini.google.com'),
  defaultOrder: ['paste', 'drop', 'input'],
  findEditor: (doc = document) => lastVisibleMatching(GEMINI_EDITOR_SELECTORS, null, doc),
  findDropTarget: (editor, doc = document) =>
    (doc.querySelector('[xapfileselectordropzone]') as HTMLElement | null) ||
    (editor?.closest('[data-testid="vega-composer"]') as HTMLElement | null) ||
    (editor?.closest('.text-input-field') as HTMLElement | null) ||
    (editor?.closest('rich-textarea') as HTMLElement | null) ||
    editor,
  findUploadScope: (editor, doc = document) =>
    (editor?.closest('[data-testid="vega-composer"]') as HTMLElement | null) ||
    (editor?.closest('[data-testid="vega-shell"]') as HTMLElement | null) ||
    (editor?.closest('input-container') as HTMLElement | null) ||
    (editor?.closest('fieldset') as HTMLElement | null) ||
    (editor?.closest('form') as HTMLElement | null) ||
    (editor?.closest('.input-area-container') as HTMLElement | null) ||
    doc.body,
  attachmentPreviewSelectors: [
    'uploader-file-preview',
    'file-preview',
    '[data-test-id*="file-preview"]',
    '[data-testid*="attachment"]',
    '.file-preview-container',
    'mat-chip',
    'mat-chip-row'
  ],
  progressSelectors: ['[role="progressbar"]', 'mat-progress-bar', 'mat-progress-spinner', 'mat-spinner']
}

export const aiStudioAdapter: SiteAdapter = {
  id: 'aistudio',
  displayName: 'Google AI Studio',
  matchesHost: (host) =>
    host === 'aistudio.google.com' ||
    host.endsWith('.aistudio.google.com') ||
    host === 'ai.dev' ||
    host.endsWith('.ai.dev'),
  defaultOrder: ['paste', 'drop', 'input'],
  findEditor: (doc = document) => lastVisibleMatching(AISTUDIO_EDITOR_SELECTORS, 'ms-system-instructions', doc),
  findDropTarget: (editor, doc = document) =>
    (doc.querySelector('[xapfileselectordropzone]') as HTMLElement | null) ||
    (editor?.closest('.prompt-box-container') as HTMLElement | null) ||
    (editor?.closest('ms-prompt-box') as HTMLElement | null) ||
    (editor?.closest('ms-prompt-input-wrapper') as HTMLElement | null) ||
    (editor?.closest('ms-chunk-editor') as HTMLElement | null) ||
    (doc.querySelector('ms-chunk-editor') as HTMLElement | null) ||
    editor,
  findUploadScope: (editor, doc = document) =>
    (editor?.closest('.prompt-box-container') as HTMLElement | null) ||
    (editor?.closest('ms-prompt-box') as HTMLElement | null) ||
    (editor?.closest('ms-prompt-input-wrapper') as HTMLElement | null) ||
    (editor?.closest('ms-chunk-input') as HTMLElement | null) ||
    (editor?.closest('footer') as HTMLElement | null) ||
    (editor?.closest('ms-chunk-editor') as HTMLElement | null) ||
    doc.body,
  attachmentPreviewSelectors: [
    'ms-file-chip',
    'ms-prompt-media',
    'ms-chunk-input-media',
    'mat-chip',
    'mat-chip-row',
    '[data-testid*="file"]',
    '[aria-label*="Remove"]'
  ],
  progressSelectors: ['[role="progressbar"]', 'mat-progress-bar', 'mat-progress-spinner', 'mat-spinner']
}
