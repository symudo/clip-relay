import { formatBytes, getMimeType, inferArchiveFileName } from '../../../protocol/ts/fileNaming'
import {
  buildAdaptiveBacktickFence,
  buildDirectoryTreeText,
  buildSingleMarkdownText
} from '../../../protocol/ts/markdownPacker'
import { buildZipArchive, type ZipBuildOptions } from '../../../protocol/ts/zipBuilder'
import {
  type ExtractedZipFile,
  readZipArchive,
  readZipManifest,
  type ZipReadOptions
} from '../../../protocol/ts/zipReader'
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
  splitPartCount: number
}

export interface RestoreAttachmentOptions {
  /** Max allowed size per individual attachment in bytes (0 = unlimited). */
  maxAttachmentBytes?: number
  zipBuildOptions?: ZipBuildOptions
  zipReadOptions?: ZipReadOptions
}

const textEncoder = new TextEncoder()

function utf8Len(str: string): number {
  return textEncoder.encode(str).byteLength
}

export function appendPartSuffix(fileName: string, part: number, total: number): string {
  const suffix = `_part${part}of${total}`
  const dot = fileName.lastIndexOf('.')
  if (dot > 0) {
    return `${fileName.slice(0, dot)}${suffix}${fileName.slice(dot)}`
  }
  return `${fileName}${suffix}`
}

/**
 * Split UTF-8 text into chunks strictly <= `maxBytes` along complete newline boundaries
 * whenever possible; falls back to UTF-8 code-point boundaries only for single lines
 * that individually exceed `maxBytes` (e.g. minified JSON/JS).
 */
export function splitTextByByteBudget(text: string, maxBytes: number): string[] {
  if (maxBytes <= 0 || utf8Len(text) <= maxBytes) return [text]

  const safeBudget = Math.max(64, maxBytes)
  const lines = text.split('\n')
  const chunks: string[] = []
  let current = ''
  let currentBytes = 0

  const flushCurrent = () => {
    if (current.length > 0) {
      chunks.push(current)
      current = ''
      currentBytes = 0
    }
  }

  const pushOversizedLine = (line: string) => {
    let slice = ''
    let sliceBytes = 0
    for (const ch of line) {
      const chBytes = utf8Len(ch)
      if (sliceBytes > 0 && sliceBytes + chBytes > safeBudget) {
        chunks.push(slice)
        slice = ch
        sliceBytes = chBytes
      } else {
        slice += ch
        sliceBytes += chBytes
      }
    }
    if (slice.length > 0) {
      current = slice
      currentBytes = sliceBytes
    }
  }

  for (let i = 0; i < lines.length; i++) {
    const piece = i < lines.length - 1 ? `${lines[i]}\n` : lines[i]
    const pieceBytes = utf8Len(piece)

    if (pieceBytes > safeBudget) {
      flushCurrent()
      pushOversizedLine(piece)
      continue
    }

    if (currentBytes > 0 && currentBytes + pieceBytes > safeBudget) {
      flushCurrent()
    }
    current += piece
    currentBytes += pieceBytes
  }

  flushCurrent()
  return chunks.length > 0 ? chunks : ['']
}

/**
 * Convert plain text into 1 or more UTF-8 file attachments obeying `maxAttachmentBytes`
 * (0 = unlimited) without ever breaking lines or multi-byte characters.
 */
export function splitPlainTextAttachment(
  text: string,
  baseFileName: string,
  maxAttachmentBytes = 0
): RestoredAttachment[] {
  const mimeType = getMimeType(baseFileName)
  const rawBytes = textEncoder.encode(text)
  if (maxAttachmentBytes <= 0 || rawBytes.byteLength <= maxAttachmentBytes) {
    return [{ fileName: baseFileName, mimeType, bytes: rawBytes }]
  }

  const parts = splitTextByByteBudget(text, maxAttachmentBytes)
  if (parts.length <= 1) {
    return [{ fileName: baseFileName, mimeType, bytes: rawBytes }]
  }

  return parts.map((chunk, idx) => ({
    fileName: appendPartSuffix(baseFileName, idx + 1, parts.length),
    mimeType,
    bytes: textEncoder.encode(chunk)
  }))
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

function splitPathWithPartSuffix(relPath: string, part: number, total: number): string {
  const slash = relPath.lastIndexOf('/')
  if (slash >= 0) {
    return `${relPath.slice(0, slash + 1)}${appendPartSuffix(relPath.slice(slash + 1), part, total)}`
  }
  return appendPartSuffix(relPath, part, total)
}

function splitPathWithUniquePartSuffix(relPath: string, part: number, total: number, usedPaths: Set<string>): string {
  const baseCandidate = splitPathWithPartSuffix(relPath, part, total)
  if (!usedPaths.has(baseCandidate.toLowerCase())) {
    usedPaths.add(baseCandidate.toLowerCase())
    return baseCandidate
  }
  const slash = relPath.lastIndexOf('/')
  const dir = slash >= 0 ? relPath.slice(0, slash + 1) : ''
  const name = slash >= 0 ? relPath.slice(slash + 1) : relPath
  const dot = name.lastIndexOf('.')
  const stem = dot > 0 ? name.slice(0, dot) : name
  const ext = dot > 0 ? name.slice(dot) : ''
  for (let salt = 2; salt < 9999; salt++) {
    const candidate = `${dir}${stem}_split${salt}_part${part}of${total}${ext}`
    if (!usedPaths.has(candidate.toLowerCase())) {
      usedPaths.add(candidate.toLowerCase())
      return candidate
    }
  }
  return baseCandidate
}

interface BuiltZipBucket {
  entries: ExtractedZipFile[]
  zipBytes: Uint8Array
}

async function buildSingleZipBucket(
  entries: ExtractedZipFile[],
  zipBuildOptions?: ZipBuildOptions
): Promise<BuiltZipBucket> {
  const built = await buildZipArchive(
    entries.map((f) => ({ relativePath: f.relativePath, content: f.bytes })),
    zipBuildOptions
  )
  return { entries, zipBytes: built.bytes }
}

async function expandOversizedSingleFileForZip(
  file: ExtractedZipFile,
  maxAttachmentBytes: number,
  existingPaths: Set<string>,
  zipBuildOptions?: ZipBuildOptions
): Promise<BuiltZipBucket[]> {
  if (file.isBinary || file.isMedia || typeof file.textContent !== 'string') {
    throw new Error(
      `单个文件「${file.relativePath}」(${formatBytes(file.bytes.byteLength)}) 超过单附件上限 ${formatBytes(maxAttachmentBytes)} 且不可无损拆分；请调大上限、设为 0（不限），或在工作台取消勾选该文件`
    )
  }

  // Leave headroom for ZIP headers & central directory so every generated part stays <= maxAttachmentBytes
  let rawBudget = Math.max(256, maxAttachmentBytes - 4096)
  for (let attempt = 0; attempt < 4; attempt++) {
    const textChunks = splitTextByByteBudget(file.textContent, rawBudget)
    if (textChunks.length <= 1) {
      rawBudget = Math.max(256, Math.floor(rawBudget * 0.6))
      continue
    }
    const attemptPaths = new Set(existingPaths)
    const buckets: BuiltZipBucket[] = []
    let allFit = true
    for (let i = 0; i < textChunks.length; i++) {
      const partText = textChunks[i]
      const uniquePartPath = splitPathWithUniquePartSuffix(file.relativePath, i + 1, textChunks.length, attemptPaths)
      const partEntry: ExtractedZipFile = {
        ...file,
        relativePath: uniquePartPath,
        bytes: textEncoder.encode(partText),
        textContent: partText
      }
      const built = await buildSingleZipBucket([partEntry], zipBuildOptions)
      if (built.zipBytes.byteLength > maxAttachmentBytes) {
        allFit = false
        break
      }
      buckets.push(built)
    }
    if (allFit && buckets.length > 0) {
      for (const b of buckets) {
        for (const e of b.entries) existingPaths.add(e.relativePath.toLowerCase())
      }
      return buckets
    }
    rawBudget = Math.max(256, Math.floor(rawBudget * 0.7))
  }

  throw new Error(
    `单个文本文件「${file.relativePath}」(${formatBytes(file.bytes.byteLength)}) 无法在当前上限 ${formatBytes(maxAttachmentBytes)} 内完成 ZIP 封装，请适当调大单附件上限`
  )
}

async function splitBucketToFitZipLimit(
  entries: ExtractedZipFile[],
  maxAttachmentBytes: number,
  existingPaths: Set<string>,
  zipBuildOptions?: ZipBuildOptions
): Promise<BuiltZipBucket[]> {
  const built = await buildSingleZipBucket(entries, zipBuildOptions)
  if (built.zipBytes.byteLength <= maxAttachmentBytes) {
    return [built]
  }
  if (entries.length === 1) {
    return expandOversizedSingleFileForZip(entries[0], maxAttachmentBytes, existingPaths, zipBuildOptions)
  }

  // Split near the weighted midpoint to preserve directory locality and minimize rebuilds
  const weights = entries.map((e) => Math.max(1, e.bytes.byteLength))
  const totalWeight = weights.reduce((a, b) => a + b, 0)
  let acc = 0
  let splitIdx = 1
  for (let i = 0; i < entries.length - 1; i++) {
    acc += weights[i]
    splitIdx = i + 1
    if (acc >= totalWeight / 2) break
  }

  const left = await splitBucketToFitZipLimit(
    entries.slice(0, splitIdx),
    maxAttachmentBytes,
    existingPaths,
    zipBuildOptions
  )
  const right = await splitBucketToFitZipLimit(
    entries.slice(splitIdx),
    maxAttachmentBytes,
    existingPaths,
    zipBuildOptions
  )
  return [...left, ...right]
}

async function buildSplitZipAttachments(
  files: ExtractedZipFile[],
  baseZipName: string,
  maxAttachmentBytes: number,
  zipBuildOptions?: ZipBuildOptions
): Promise<RestoredAttachment[]> {
  // Sort by relative path so sibling files stay together inside the same ZIP volume
  const ordered = [...files].sort((a, b) => a.relativePath.localeCompare(b.relativePath))
  const existingPaths = new Set(ordered.map((f) => f.relativePath.toLowerCase()))

  // Coarse grouping by estimated compressed size (binary ~1.0x, text ~0.45x)
  const coarseGroups: ExtractedZipFile[][] = []
  let curGroup: ExtractedZipFile[] = []
  let curEst = 1024

  for (const f of ordered) {
    const est = (f.isBinary || f.isMedia ? f.bytes.byteLength : Math.ceil(f.bytes.byteLength * 0.45)) + 160
    if (curGroup.length > 0 && curEst + est > maxAttachmentBytes) {
      coarseGroups.push(curGroup)
      curGroup = [f]
      curEst = 1024 + est
    } else {
      curGroup.push(f)
      curEst += est
    }
  }
  if (curGroup.length > 0) coarseGroups.push(curGroup)

  // Verify every group against real compressed ZIP size and recursively split any overflowing bucket
  let buckets: BuiltZipBucket[] = []
  for (const group of coarseGroups) {
    const fitted = await splitBucketToFitZipLimit(group, maxAttachmentBytes, existingPaths, zipBuildOptions)
    buckets.push(...fitted)
  }

  // Merge adjacent under-filled buckets when their combined ZIP still fits cleanly within budget
  if (buckets.length > 1) {
    const merged: BuiltZipBucket[] = [buckets[0]]
    for (let i = 1; i < buckets.length; i++) {
      const prev = merged[merged.length - 1]
      const next = buckets[i]
      if (prev.zipBytes.byteLength + next.zipBytes.byteLength <= Math.floor(maxAttachmentBytes * 0.92)) {
        const candidate = await buildSingleZipBucket([...prev.entries, ...next.entries], zipBuildOptions)
        if (candidate.zipBytes.byteLength <= maxAttachmentBytes) {
          merged[merged.length - 1] = candidate
          continue
        }
      }
      merged.push(next)
    }
    buckets = merged
  }

  if (buckets.length === 1) {
    return [{ fileName: baseZipName, mimeType: 'application/zip', bytes: buckets[0].zipBytes }]
  }

  return buckets.map((b, idx) => ({
    fileName: appendPartSuffix(baseZipName, idx + 1, buckets.length),
    mimeType: 'application/zip',
    bytes: b.zipBytes
  }))
}

function formatMarkdownFileSection(path: string, language: string, body: string, partLabel?: string): string {
  const norm = body.replace(/\r\n?/g, '\n')
  const fence = buildAdaptiveBacktickFence(norm)
  const lang = (language || '').replace(/[`\s]+/g, '')
  const heading = partLabel ? `### File: \`${path}\` (${partLabel})` : `### File: \`${path}\``
  return `${heading}\n\n${fence}${lang}\n${norm}\n${fence}\n\n`
}

function buildSplitMarkdownAttachments(
  allFiles: ExtractedZipFile[],
  textFiles: ExtractedZipFile[],
  mediaMappingSection: string,
  baseMdName: string,
  maxAttachmentBytes: number
): RestoredAttachment[] {
  const fullTree = buildDirectoryTreeText(allFiles.map((f) => f.relativePath))
  const treeFence = buildAdaptiveBacktickFence(fullTree)
  const firstMetaPrefix = `# ClipRelay Bundle\n\n> Total Files: ${allFiles.length}\n\n## Directory Tree\n\n${treeFence}text\n${fullTree}\n${treeFence}\n\n${mediaMappingSection}`
  const firstHeaderBase = `${firstMetaPrefix}## Files\n\n`
  const continuationHeaderBase = '# ClipRelay Bundle (Continued)\n\n## Files\n\n'
  const continuationHeaderBytes = utf8Len(continuationHeaderBase)

  // Reserve headroom for the leading part banner (`> Part 999 / 999\n\n`)
  const partMetaReserve = 64
  const safeBudget = Math.max(512, maxAttachmentBytes - partMetaReserve)
  const maxSectionBudget = Math.max(128, safeBudget - continuationHeaderBytes)

  const partsText: string[] = []
  let current = continuationHeaderBase
  let currentBytes = continuationHeaderBytes
  let hasSectionInCurrent = false
  let pendingFirstMetaOnly: string | null = null

  if (utf8Len(firstHeaderBase) <= Math.floor(safeBudget * 0.7)) {
    current = firstHeaderBase
    currentBytes = utf8Len(firstHeaderBase)
    pendingFirstMetaOnly = firstMetaPrefix
  } else {
    // Preserve full Directory Tree & Companion Media mapping in dedicated leading chunk(s)
    // instead of silently dropping them when the tree/mapping exceeds 70% of a single part.
    const introPrefix = `# ClipRelay Bundle\n\n> Total Files: ${allFiles.length}\n\n`
    const treeTitle = '## Directory Tree\n\n'
    const treeContTitle = '## Directory Tree (Continued)\n\n'
    const treeWrapperBudget = utf8Len(`${introPrefix}${treeTitle}${treeFence}text\n\n${treeFence}\n\n`)
    const treeChunks = splitTextByByteBudget(fullTree, Math.max(128, safeBudget - treeWrapperBudget))

    for (let i = 0; i < treeChunks.length; i++) {
      const chunkFence = buildAdaptiveBacktickFence(treeChunks[i])
      const header = i === 0 ? `${introPrefix}${treeTitle}` : treeContTitle
      partsText.push(`${header}${chunkFence}text\n${treeChunks[i]}\n${chunkFence}\n\n`)
    }

    if (mediaMappingSection) {
      const mappingBytes = utf8Len(mediaMappingSection)
      if (partsText.length > 0 && utf8Len(partsText[partsText.length - 1]) + mappingBytes <= safeBudget) {
        partsText[partsText.length - 1] += mediaMappingSection
      } else {
        const mappingHeader = '## Companion Media & Binary Attachments\n\n'
        const mappingBody = mediaMappingSection.startsWith(mappingHeader)
          ? mediaMappingSection.slice(mappingHeader.length)
          : mediaMappingSection
        const mapChunks = splitTextByByteBudget(
          mappingBody.trimEnd(),
          Math.max(128, safeBudget - utf8Len(mappingHeader) - 4)
        )
        for (let i = 0; i < mapChunks.length; i++) {
          const h = i === 0 ? mappingHeader : '## Companion Media & Binary Attachments (Continued)\n\n'
          partsText.push(`${h}${mapChunks[i]}\n\n`)
        }
      }
    }
  }

  const pushSection = (section: string) => {
    const secBytes = utf8Len(section)
    if (currentBytes + secBytes > safeBudget) {
      if (hasSectionInCurrent) {
        partsText.push(current)
        current = `${continuationHeaderBase}${section}`
        currentBytes = utf8Len(current)
        hasSectionInCurrent = true
        pendingFirstMetaOnly = null
        return
      }
      if (pendingFirstMetaOnly !== null) {
        partsText.push(pendingFirstMetaOnly)
        pendingFirstMetaOnly = null
        current = `${continuationHeaderBase}${section}`
        currentBytes = utf8Len(current)
        hasSectionInCurrent = true
        return
      }
    }
    current += section
    currentBytes += secBytes
    hasSectionInCurrent = true
    pendingFirstMetaOnly = null
  }

  for (const tf of textFiles) {
    const body = tf.textContent ?? ''
    const wholeSection = formatMarkdownFileSection(tf.relativePath, tf.language, body)
    const wholeBytes = utf8Len(wholeSection)

    if (wholeBytes <= maxSectionBudget) {
      pushSection(wholeSection)
      continue
    }

    // Single large text file: compute exact per-file wrapper bytes (path + lang + adaptive fence)
    // so every generated chunk stays strictly within `maxAttachmentBytes`.
    const norm = body.replace(/\r\n?/g, '\n')
    const lang = (tf.language || '').replace(/[`\s]+/g, '')
    const worstFence = buildAdaptiveBacktickFence(norm)
    const worstHeading = `### File: \`${tf.relativePath}\` (Part 9999/9999)`
    const wrapperBytes = utf8Len(`${worstHeading}\n\n${worstFence}${lang}\n\n${worstFence}\n\n`)
    const bodyBudget = Math.max(64, maxSectionBudget - wrapperBytes)
    const bodyParts = splitTextByByteBudget(norm, bodyBudget)
    for (let i = 0; i < bodyParts.length; i++) {
      const subSection = formatMarkdownFileSection(
        tf.relativePath,
        tf.language,
        bodyParts[i],
        `Part ${i + 1}/${bodyParts.length}`
      )
      pushSection(subSection)
    }
  }

  if (hasSectionInCurrent) {
    partsText.push(current)
  } else if (pendingFirstMetaOnly !== null) {
    partsText.push(pendingFirstMetaOnly)
  }

  if (partsText.length <= 1) {
    return [
      {
        fileName: baseMdName,
        mimeType: 'text/markdown',
        bytes: textEncoder.encode(partsText[0] || '')
      }
    ]
  }

  return partsText.map((body, idx) => {
    const stamped = `> Part ${idx + 1} / ${partsText.length}\n\n${body}`
    return {
      fileName: appendPartSuffix(baseMdName, idx + 1, partsText.length),
      mimeType: 'text/markdown',
      bytes: textEncoder.encode(stamped)
    }
  })
}

export async function buildRestoreAttachments(
  files: ExtractedZipFile[],
  mode: RestoreMode,
  customName = '',
  prebuiltZipBytes?: Uint8Array,
  prebuiltZipName?: string,
  options: RestoreAttachmentOptions = {}
): Promise<RestoreOutput> {
  if (files.length === 0) {
    throw new Error('没有可导出的文件')
  }

  const maxAttachmentBytes = Math.max(0, Math.floor(options.maxAttachmentBytes ?? 0))
  const textFiles = files.filter((f) => !f.isMedia)
  const mediaFiles = files.filter((f) => f.isMedia)

  if (mode === 'zip') {
    const { fileName: baseZipName } = inferArchiveFileName(
      files.map((f) => f.relativePath),
      '.zip',
      customName || prebuiltZipName || ''
    )

    if (prebuiltZipBytes && (maxAttachmentBytes <= 0 || prebuiltZipBytes.byteLength <= maxAttachmentBytes)) {
      return {
        attachments: [{ fileName: baseZipName, mimeType: 'application/zip', bytes: prebuiltZipBytes }],
        summary: `完整目录树 ZIP (${files.length} 文件${mediaFiles.length > 0 ? `，含 ${mediaFiles.length} 媒体/非文本` : ''})`,
        textFileCount: textFiles.length,
        mediaFileCount: mediaFiles.length,
        splitPartCount: 1
      }
    }

    if (maxAttachmentBytes <= 0) {
      const zip = await buildZipArchive(
        files.map((f) => ({ relativePath: f.relativePath, content: f.bytes })),
        options.zipBuildOptions
      )
      return {
        attachments: [{ fileName: baseZipName, mimeType: 'application/zip', bytes: zip.bytes }],
        summary: `完整目录树 ZIP (${zip.fileCount} 文件${mediaFiles.length > 0 ? `，含 ${mediaFiles.length} 媒体/非文本` : ''})`,
        textFileCount: textFiles.length,
        mediaFileCount: mediaFiles.length,
        splitPartCount: 1
      }
    }

    // Fast path: if not reusing prebuilt bytes, try single ZIP first only when incompressible
    // binary/media bytes alone do not already exceed the limit.
    const binaryRawTotal = files.reduce((sum, f) => sum + (f.isBinary || f.isMedia ? f.bytes.byteLength : 0), 0)
    if (!prebuiltZipBytes && binaryRawTotal <= maxAttachmentBytes) {
      const whole = await buildZipArchive(
        files.map((f) => ({ relativePath: f.relativePath, content: f.bytes })),
        options.zipBuildOptions
      )
      if (whole.bytes.byteLength <= maxAttachmentBytes) {
        return {
          attachments: [{ fileName: baseZipName, mimeType: 'application/zip', bytes: whole.bytes }],
          summary: `完整目录树 ZIP (${whole.fileCount} 文件${mediaFiles.length > 0 ? `，含 ${mediaFiles.length} 媒体/非文本` : ''})`,
          textFileCount: textFiles.length,
          mediaFileCount: mediaFiles.length,
          splitPartCount: 1
        }
      }
    }

    const splitZips = await buildSplitZipAttachments(files, baseZipName, maxAttachmentBytes, options.zipBuildOptions)
    const splitLabel =
      splitZips.length > 1
        ? `已按 ≤${formatBytes(maxAttachmentBytes)} 自动拆分为 ${splitZips.length} 个独立 ZIP (${files.length} 文件)`
        : `完整目录树 ZIP (${files.length} 文件${mediaFiles.length > 0 ? `，含 ${mediaFiles.length} 媒体/非文本` : ''})`
    return {
      attachments: splitZips,
      summary: splitLabel,
      textFileCount: textFiles.length,
      mediaFileCount: mediaFiles.length,
      splitPartCount: splitZips.length
    }
  }

  // Hybrid mode: merge all text/code into Markdown with full ASCII tree + extract all images/PDFs/binaries as standalone File attachments
  if (maxAttachmentBytes > 0) {
    const oversizedMedia = mediaFiles.filter((mf) => mf.bytes.byteLength > maxAttachmentBytes)
    if (oversizedMedia.length > 0) {
      const sample = oversizedMedia
        .slice(0, 3)
        .map((m) => `「${m.relativePath}」(${formatBytes(m.bytes.byteLength)})`)
        .join('、')
      throw new Error(
        `媒体/非文本文件 ${sample}${oversizedMedia.length > 3 ? ` 等 ${oversizedMedia.length} 个` : ''} 超过单附件上限 ${formatBytes(maxAttachmentBytes)} 且不可无损拆分；请调大上限、设为 0（不限），或在工作台取消勾选`
      )
    }
  }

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

  let mdPartCount = 0
  if (textFiles.length > 0 && mdFileName) {
    const mdItems = files.map((f) => ({
      relativePath: f.relativePath,
      language: f.language,
      content: f.textContent ?? '',
      isBinary: f.isMedia
    }))
    let mappingSection = ''
    if (mediaWithNames.length > 0) {
      const mappingLines = mediaWithNames.map(({ file: m, uniqueName }) =>
        uniqueName !== m.relativePath
          ? `- \`${m.relativePath}\` → 附件 \`${uniqueName}\` (${m.mimeType})`
          : `- \`${m.relativePath}\` (${m.mimeType})`
      )
      mappingSection = `## Companion Media & Binary Attachments\n\n${mappingLines.join('\n')}\n\n`
    }

    let mdText = buildSingleMarkdownText(mdItems, 'ClipRelay Bundle')
    if (mappingSection) {
      mdText = `${mdText}\n${mappingSection.trimEnd()}\n`
    }
    const mdBytes = textEncoder.encode(mdText)

    if (maxAttachmentBytes <= 0 || mdBytes.byteLength <= maxAttachmentBytes) {
      attachments.push({
        fileName: mdFileName,
        mimeType: 'text/markdown',
        bytes: mdBytes
      })
      mdPartCount = 1
    } else {
      const splitMds = buildSplitMarkdownAttachments(files, textFiles, mappingSection, mdFileName, maxAttachmentBytes)
      attachments.push(...splitMds)
      mdPartCount = splitMds.length
    }
  }

  for (const { file: mf, uniqueName } of mediaWithNames) {
    attachments.push({
      fileName: uniqueName,
      mimeType: mf.mimeType || 'application/octet-stream',
      bytes: mf.bytes
    })
  }

  const mdDesc =
    mdPartCount > 1
      ? `${mdPartCount} 份拆分代码 .md (≤${formatBytes(maxAttachmentBytes)})`
      : textFiles.length > 0
        ? `代码 .md (${textFiles.length} 文件)`
        : ''
  const summary =
    textFiles.length > 0 && mediaFiles.length > 0
      ? `${mdDesc} + ${mediaFiles.length} 个独立媒体/文件附件`
      : textFiles.length > 0
        ? mdPartCount > 1
          ? `已按 ≤${formatBytes(maxAttachmentBytes)} 拆分为 ${mdPartCount} 份独立 .md (${textFiles.length} 个代码文件)`
          : `单文件 .md (${textFiles.length} 个代码文件)`
        : `${mediaFiles.length} 个独立媒体/文件附件`

  return {
    attachments,
    summary,
    textFileCount: textFiles.length,
    mediaFileCount: mediaFiles.length,
    splitPartCount: Math.max(1, mdPartCount)
  }
}

export async function restoreZipBytesToAttachments(
  zipBytes: Uint8Array,
  archiveName: string,
  mode: RestoreMode,
  excludeSensitive: boolean,
  customName = '',
  options: RestoreAttachmentOptions = {}
): Promise<RestoreOutput> {
  const maxAttachmentBytes = Math.max(0, Math.floor(options.maxAttachmentBytes ?? 0))
  const fitsZipLimit = maxAttachmentBytes <= 0 || zipBytes.byteLength <= maxAttachmentBytes

  if (mode === 'zip' && fitsZipLimit) {
    const manifest = readZipManifest(zipBytes)
    const filteredManifest = excludeSensitive ? manifest.filter((e) => !e.isSensitive) : manifest
    if (filteredManifest.length === 0) {
      throw new Error('归档中没有可注入的非敏感文件（请在侧边栏读入工作台手动勾选）')
    }
    if (filteredManifest.length === manifest.length) {
      const { fileName: baseZipName } = inferArchiveFileName(
        manifest.map((e) => e.relativePath),
        '.zip',
        customName || archiveName || ''
      )
      let mediaFileCount = 0
      for (const entry of manifest) {
        if (entry.isMedia) mediaFileCount++
      }
      const textFileCount = manifest.length - mediaFileCount
      return {
        attachments: [{ fileName: baseZipName, mimeType: 'application/zip', bytes: zipBytes }],
        summary: `完整目录树 ZIP (${manifest.length} 文件${mediaFileCount > 0 ? `，含 ${mediaFileCount} 媒体/非文本` : ''})`,
        textFileCount,
        mediaFileCount,
        splitPartCount: 1
      }
    }
  }

  const allEntries = await readZipArchive(zipBytes, options.zipReadOptions)
  const filtered = excludeSensitive ? allEntries.filter((e) => !e.isSensitive) : allEntries
  if (filtered.length === 0) {
    throw new Error('归档中没有可注入的非敏感文件（请在侧边栏读入工作台手动勾选）')
  }
  const canReusePrebuilt = mode === 'zip' && filtered.length === allEntries.length
  return buildRestoreAttachments(
    filtered,
    mode,
    customName,
    canReusePrebuilt ? zipBytes : undefined,
    canReusePrebuilt ? archiveName : undefined,
    options
  )
}
