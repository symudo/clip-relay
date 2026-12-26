import { inferArchiveFileName } from '../../../protocol/ts/fileNaming'
import { buildSingleMarkdownText } from '../../../protocol/ts/markdownPacker'
import { buildZipArchive } from '../../../protocol/ts/zipBuilder'
import { type ExtractedZipFile, readZipArchive } from '../../../protocol/ts/zipReader'
import type { RestoreMode } from './settings'

export interface RestoredAttachment {
  fileName: string
  mimeType: string
  bytes: Uint8Array
}

export interface RestoreOutput {
  attachments: RestoredAttachment[]
  summary: string
  textFileCount: number
  mediaFileCount: number
}

function makeUniqueAttachmentName(relPath: string, usedNames: Set<string>): string {
  const base = relPath.split('/').pop() || 'file.bin'
  const lowerBase = base.toLowerCase()
  if (!usedNames.has(lowerBase)) {
    usedNames.add(lowerBase)
    return base
  }
  const flattened = relPath.replace(/\//g, '__')
  if (!usedNames.has(flattened.toLowerCase())) {
    usedNames.add(flattened.toLowerCase())
    return flattened
  }
  const dot = base.lastIndexOf('.')
  const stem = dot > 0 ? base.slice(0, dot) : base
  const ext = dot > 0 ? base.slice(dot) : ''
  for (let i = 2; i < 9999; i++) {
    const candidate = `${stem}_${i}${ext}`
    if (!usedNames.has(candidate.toLowerCase())) {
      usedNames.add(candidate.toLowerCase())
      return candidate
    }
  }
  return flattened
}

export async function buildRestoreAttachments(
  files: ExtractedZipFile[],
  mode: RestoreMode,
  customName = '',
  prebuiltZipBytes?: Uint8Array,
  prebuiltZipName?: string
): Promise<RestoreOutput> {
  if (files.length === 0) {
    throw new Error('没有可导出的文件')
  }

  const textFiles = files.filter((f) => !f.isBinary)
  const mediaFiles = files.filter((f) => f.isBinary)

  if (mode === 'zip') {
    if (prebuiltZipBytes && !customName) {
      const name =
        prebuiltZipName && prebuiltZipName.toLowerCase().endsWith('.zip')
          ? prebuiltZipName
          : inferArchiveFileName(
              files.map((f) => f.relativePath),
              '.zip',
              prebuiltZipName || ''
            ).fileName
      return {
        attachments: [{ fileName: name, mimeType: 'application/zip', bytes: prebuiltZipBytes }],
        summary: `完整目录树 ZIP (${files.length} 文件${mediaFiles.length > 0 ? `，含 ${mediaFiles.length} 媒体/非文本` : ''})`,
        textFileCount: textFiles.length,
        mediaFileCount: mediaFiles.length
      }
    }

    const zip = await buildZipArchive(files.map((f) => ({ relativePath: f.relativePath, content: f.bytes })))
    const { fileName } = inferArchiveFileName(
      files.map((f) => f.relativePath),
      '.zip',
      customName
    )
    return {
      attachments: [{ fileName, mimeType: 'application/zip', bytes: zip.bytes }],
      summary: `完整目录树 ZIP (${zip.fileCount} 文件${mediaFiles.length > 0 ? `，含 ${mediaFiles.length} 媒体/非文本` : ''})`,
      textFileCount: textFiles.length,
      mediaFileCount: mediaFiles.length
    }
  }

  // Hybrid mode: merge all text/code into 1 Markdown with full ASCII tree + extract all images/PDFs/binaries as standalone File attachments!
  const attachments: RestoredAttachment[] = []
  const usedNames = new Set<string>()
  const mdFileName =
    textFiles.length > 0
      ? inferArchiveFileName(
          files.map((f) => f.relativePath),
          '.md',
          customName
        ).fileName
      : null
  if (mdFileName) {
    usedNames.add(mdFileName.toLowerCase())
  }

  const mediaWithNames = mediaFiles.map((mf) => ({
    file: mf,
    uniqueName: makeUniqueAttachmentName(mf.relativePath, usedNames)
  }))

  if (textFiles.length > 0 && mdFileName) {
    const mdItems = files.map((f) => ({
      relativePath: f.relativePath,
      language: f.language,
      content: f.textContent ?? '',
      isBinary: f.isBinary
    }))
    let mdText = buildSingleMarkdownText(mdItems, 'ClipRelay Bundle')
    if (mediaWithNames.length > 0) {
      const mappingLines = mediaWithNames.map(({ file: m, uniqueName }) =>
        uniqueName !== m.relativePath
          ? `- \`${m.relativePath}\` → 附件 \`${uniqueName}\` (${m.mimeType})`
          : `- \`${m.relativePath}\` (${m.mimeType})`
      )
      mdText = `${mdText}\n## Companion Media & Binary Attachments\n\n${mappingLines.join('\n')}\n`
    }
    attachments.push({
      fileName: mdFileName,
      mimeType: 'text/markdown',
      bytes: new TextEncoder().encode(mdText)
    })
  }

  for (const { file: mf, uniqueName } of mediaWithNames) {
    attachments.push({
      fileName: uniqueName,
      mimeType: mf.mimeType || 'application/octet-stream',
      bytes: mf.bytes
    })
  }

  const summary =
    textFiles.length > 0 && mediaFiles.length > 0
      ? `代码 .md (${textFiles.length} 文件) + ${mediaFiles.length} 个独立媒体/文件附件`
      : textFiles.length > 0
        ? `单文件 .md (${textFiles.length} 个代码文件)`
        : `${mediaFiles.length} 个独立媒体/文件附件`

  return {
    attachments,
    summary,
    textFileCount: textFiles.length,
    mediaFileCount: mediaFiles.length
  }
}

export async function restoreZipBytesToAttachments(
  zipBytes: Uint8Array,
  archiveName: string,
  mode: RestoreMode,
  excludeSensitive: boolean,
  customName = ''
): Promise<RestoreOutput> {
  const allEntries = await readZipArchive(zipBytes)
  const filtered = excludeSensitive ? allEntries.filter((e) => !e.isSensitive) : allEntries
  if (filtered.length === 0) {
    throw new Error('归档中没有可注入的非敏感文件（请在侧边栏读入工作台手动勾选）')
  }
  const canReusePrebuilt = mode === 'zip' && filtered.length === allEntries.length && !customName
  return buildRestoreAttachments(
    filtered,
    mode,
    customName,
    canReusePrebuilt ? zipBytes : undefined,
    canReusePrebuilt ? archiveName : undefined
  )
}
