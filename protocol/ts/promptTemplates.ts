export interface PromptTemplate {
  id: string
  name: string
  instructions: string
  template: string
  builtin?: boolean
}

export interface PromptTemplateContext {
  instructions?: string
  directory_tree?: string
  files?: string
  file_count?: number | string
}

export const BUILTIN_PROMPT_TEMPLATES: readonly PromptTemplate[] = [
  {
    id: 'none',
    name: 'None',
    instructions: '',
    template: '',
    builtin: true
  },
  {
    id: 'code_review',
    name: 'Code Review',
    instructions:
      'Review the provided code for bugs, security vulnerabilities, edge cases, performance issues, and maintainability improvements. Prioritize concrete findings with file paths and actionable fixes.',
    template: '',
    builtin: true
  },
  {
    id: 'bug_fix',
    name: 'Bug Fix',
    instructions:
      'Analyze the provided code to identify the root cause of the issue, explain why it occurs, and propose a minimal, safe fix with regression test coverage.',
    template: '',
    builtin: true
  },
  {
    id: 'refactor',
    name: 'Refactor',
    instructions:
      'Refactor the provided code to improve clarity, modularity, and maintainability while strictly preserving existing external behavior and public contracts.',
    template: '',
    builtin: true
  },
  {
    id: 'explain',
    name: 'Explain',
    instructions:
      'Explain the architecture, key data flows, and important design decisions in the provided code clearly and concisely.',
    template: '',
    builtin: true
  }
] as const

const BUILTIN_TEMPLATE_IDS = new Set(BUILTIN_PROMPT_TEMPLATES.map((t) => t.id))
const PLACEHOLDER_RE = /\{\{\s*(instructions|directory_tree|files|file_count)\s*\}\}/g
const MAX_CUSTOM_TEMPLATES = 50
const MAX_TEMPLATE_NAME_LEN = 80
const MAX_TEMPLATE_BODY_LEN = 16_000

/**
 * Zero-dependency, single-pass literal placeholder renderer.
 * Supports `{{instructions}}`, `{{directory_tree}}`, `{{files}}`, and `{{file_count}}`.
 * Never evaluates JavaScript or recursively expands substituted content.
 */
export function renderPromptTemplate(template: string, context: PromptTemplateContext): string {
  if (!template) return ''
  return template.replace(PLACEHOLDER_RE, (_match, key: string) => {
    switch (key) {
      case 'instructions':
        return context.instructions ?? ''
      case 'directory_tree':
        return context.directory_tree ?? ''
      case 'files':
        return context.files ?? ''
      case 'file_count':
        return context.file_count !== undefined ? String(context.file_count) : ''
      default:
        return ''
    }
  })
}

export function isBuiltinTemplateId(id: string): boolean {
  return BUILTIN_TEMPLATE_IDS.has(id)
}

export function sanitizeCustomTemplates(raw: unknown): PromptTemplate[] {
  if (!Array.isArray(raw)) return []
  const result: PromptTemplate[] = []
  const seenIds = new Set<string>(BUILTIN_TEMPLATE_IDS)

  for (const item of raw) {
    if (result.length >= MAX_CUSTOM_TEMPLATES) break
    if (!item || typeof item !== 'object') continue
    const rec = item as Record<string, unknown>
    const rawId = typeof rec.id === 'string' ? rec.id.trim() : ''
    const rawName = typeof rec.name === 'string' ? rec.name.trim() : ''
    const rawInstructions = typeof rec.instructions === 'string' ? rec.instructions : ''
    const rawTemplate = typeof rec.template === 'string' ? rec.template : ''

    if (!rawId || seenIds.has(rawId)) continue
    const name = rawName.slice(0, MAX_TEMPLATE_NAME_LEN)
    if (!name) continue

    seenIds.add(rawId)
    result.push({
      id: rawId.slice(0, 64),
      name,
      instructions: rawInstructions.slice(0, MAX_TEMPLATE_BODY_LEN),
      template: rawTemplate.slice(0, MAX_TEMPLATE_BODY_LEN),
      builtin: false
    })
  }
  return result
}

export function getAllPromptTemplates(customTemplates: readonly PromptTemplate[] = []): PromptTemplate[] {
  return [...BUILTIN_PROMPT_TEMPLATES, ...customTemplates]
}

export function resolvePromptTemplate(
  idOrRaw: string | null | undefined,
  customTemplates: readonly PromptTemplate[] = []
): PromptTemplate | null {
  const key = (idOrRaw ?? '').trim()
  if (!key || key === 'none') return null

  const builtin = BUILTIN_PROMPT_TEMPLATES.find((t) => t.id === key)
  if (builtin) return builtin.id === 'none' ? null : builtin

  const custom = customTemplates.find((t) => t.id === key)
  if (custom) return custom

  return null
}

/**
 * Resolves the instruction text for an XML `<instruction>` block from a PromptTemplate.
 * If the template has a custom `template` body, renders it with the provided context
 * (excluding `files` to avoid duplicating the `<files>` section inside `<instruction>`).
 */
export function resolveTemplateInstruction(
  template: PromptTemplate | null | undefined,
  context: Omit<PromptTemplateContext, 'instructions'> = {}
): string {
  if (!template || template.id === 'none') return ''
  if (template.template.trim()) {
    return renderPromptTemplate(template.template, {
      instructions: template.instructions,
      directory_tree: context.directory_tree ?? '',
      files: context.files ?? '',
      file_count: context.file_count ?? 0
    }).trim()
  }
  return template.instructions.trim()
}
