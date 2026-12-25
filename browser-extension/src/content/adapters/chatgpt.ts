import { lastVisibleMatching, type SiteAdapter } from './types'

const CHATGPT_EDITOR_SELECTORS = [
  'div.ProseMirror[contenteditable="true"]',
  'div#prompt-textarea.ProseMirror[contenteditable="true"]',
  '#prompt-textarea[contenteditable="true"]',
  'textarea#prompt-textarea',
  'textarea#mobile-composer-prompt',
  'form div[contenteditable="true"][role="textbox"]',
  'div[contenteditable="true"][role="textbox"]',
  'form textarea[data-id="root"]',
  'form textarea[placeholder]',
  'form textarea'
]

const CHATGPT_EXCLUDE = 'dialog, [role="dialog"], [role="search"], [data-testid^="conversation-turn-"]'

function composerScope(editor: HTMLElement | null): HTMLElement | null {
  if (!editor) return null
  return (
    (editor.closest('form[data-type="unified-composer"]') as HTMLElement | null) ||
    (editor.closest('form') as HTMLElement | null) ||
    (editor.closest('#composer-background') as HTMLElement | null) ||
    (editor.closest('[data-testid="composer"]') as HTMLElement | null)
  )
}

export const chatgptAdapter: SiteAdapter = {
  id: 'chatgpt',
  displayName: 'ChatGPT',
  matchesHost: (host) =>
    host === 'chatgpt.com' ||
    host.endsWith('.chatgpt.com') ||
    host === 'chat.openai.com' ||
    host.endsWith('.chat.openai.com'),
  defaultOrder: ['input', 'paste', 'drop'],
  findEditor: (doc = document) => lastVisibleMatching(CHATGPT_EDITOR_SELECTORS, CHATGPT_EXCLUDE, doc),
  findDropTarget: (editor) => composerScope(editor) || editor,
  findUploadScope: (editor, doc = document) =>
    composerScope(editor) ||
    (doc.querySelector('#composer-background') as HTMLElement | null) ||
    (editor?.closest('[data-testid="composer"]') as HTMLElement | null) ||
    doc.body,
  attachmentPreviewSelectors: [
    '[data-testid="file-thumbnail"]',
    '[data-testid="attachment-item"]',
    '[data-testid*="composer-attachment"]',
    'button[aria-label*="Remove"]',
    'button[aria-label*="移除"]'
  ],
  progressSelectors: ['[role="progressbar"]', 'svg.animate-spin', '[data-testid*="upload-progress"]']
}
