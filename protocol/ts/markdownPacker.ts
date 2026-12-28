import { normalizePath } from './blockclipParser'

export interface MarkdownPackItem {
  relativePath: string
  language?: string
  content: string
  isBinary?: boolean
}

interface TreeNode {
  dirs: Map<string, TreeNode>
  files: string[]
}

function createTreeNode(): TreeNode {
  return { dirs: new Map(), files: [] }
}

export function buildDirectoryTreeText(paths: string[]): string {
  const root = createTreeNode()
  for (const rawPath of paths) {
    const clean = normalizePath(rawPath)
    if (!clean) continue
    const parts = clean.split('/')
    let node = root
    for (let i = 0; i < parts.length - 1; i++) {
      const seg = parts[i]
      let child = node.dirs.get(seg)
      if (!child) {
        child = createTreeNode()
        node.dirs.set(seg, child)
      }
      node = child
    }
    const fileName = parts[parts.length - 1]
    if (!node.files.includes(fileName)) node.files.push(fileName)
  }

  const lines: string[] = ['.']

  function render(node: TreeNode, prefix: string): void {
    const dirNames = Array.from(node.dirs.keys()).sort((a, b) => a.localeCompare(b))
    const fileNames = Array.from(node.files).sort((a, b) => a.localeCompare(b))
    const entries: Array<{ name: string; isDir: boolean }> = [
      ...dirNames.map((name) => ({ name, isDir: true })),
      ...fileNames.map((name) => ({ name, isDir: false }))
    ]

    entries.forEach((entry, idx) => {
      const isLast = idx === entries.length - 1
      const connector = isLast ? '└── ' : '├── '
      lines.push(`${prefix}${connector}${entry.name}${entry.isDir ? '/' : ''}`)
      if (entry.isDir) {
        const nextPrefix = `${prefix}${isLast ? '    ' : '│   '}`
        const sub = node.dirs.get(entry.name)
        if (sub) render(sub, nextPrefix)
      }
    })
  }

  render(root, '')
  return lines.join('\n')
}

export function buildAdaptiveBacktickFence(text: string): string {
  const matches = text.match(/`{3,}/g)
  if (!matches) return '```'
  let maxLen = 3
  for (const m of matches) {
    if (m.length > maxLen) maxLen = m.length
  }
  return '`'.repeat(maxLen + 1)
}

export function buildSingleMarkdownText(items: MarkdownPackItem[], workspaceTitle = 'BlockClip Context'): string {
  const normalized = items
    .map((item) => ({
      ...item,
      relativePath: normalizePath(item.relativePath)
    }))
    .filter((item) => item.relativePath.length > 0)

  const tree = buildDirectoryTreeText(normalized.map((i) => i.relativePath))
  const treeFence = buildAdaptiveBacktickFence(tree)
  const sections: string[] = [
    `# ${workspaceTitle}`,
    '',
    `> Files: ${normalized.length}`,
    '',
    '## Directory Tree',
    '',
    `${treeFence}text`,
    tree,
    treeFence,
    '',
    '## Files',
    ''
  ]

  for (const item of normalized) {
    sections.push(`### File: \`${item.relativePath}\``, '')
    if (item.isBinary) {
      sections.push(`> *(Binary file placeholder: \`${item.relativePath}\`)*`, '')
      continue
    }
    const body = item.content.replace(/\r\n?/g, '\n')
    const fence = buildAdaptiveBacktickFence(body)
    const lang = (item.language || '').replace(/[`\s]+/g, '')
    sections.push(`${fence}${lang}`, body, fence, '')
  }

  return sections.join('\n')
}
