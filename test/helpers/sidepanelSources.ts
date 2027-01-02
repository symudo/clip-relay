import fs from 'node:fs'
import path from 'node:path'

export interface SidepanelSourceFile {
  fileName: string
  filePath: string
  source: string
}

export function readSidepanelProductionSources(): SidepanelSourceFile[] {
  const sidepanelDir = path.resolve(process.cwd(), 'browser-extension/src/sidepanel')
  const entries = fs
    .readdirSync(sidepanelDir, { withFileTypes: true })
    .filter(
      (entry) =>
        entry.isFile() &&
        entry.name.endsWith('.ts') &&
        !entry.name.endsWith('.test.ts') &&
        !entry.name.endsWith('.d.ts')
    )
    .map((entry) => entry.name)
    .sort()

  return entries.map((fileName) => {
    const filePath = path.join(sidepanelDir, fileName)
    return {
      fileName,
      filePath,
      source: fs.readFileSync(filePath, 'utf8')
    }
  })
}
