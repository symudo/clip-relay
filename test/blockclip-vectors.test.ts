import * as assert from 'node:assert/strict'
import * as crypto from 'node:crypto'
import * as fs from 'node:fs'
import * as path from 'node:path'
import { describe, it } from 'node:test'
import {
  estimateBlockClipForChat,
  isSensitivePath,
  mergeParsedFiles,
  parseBlockClipText
} from '../protocol/ts/blockclipParser'

interface ProducerInput {
  relativePath: string
  isBinary: boolean
  language?: string
  lineRange?: string
  content?: string
}

interface ExpectedFile {
  relativePath: string
  language: string
  isBinary: boolean
  snippetCount: number
  isSensitive: boolean
  content: string
}

interface BlockClipVectorCase {
  name: string
  description: string
  producerInputs: ProducerInput[] | null
  blockClipText: string
  expectedRustEmpty: boolean
  expectedFiles: ExpectedFile[]
}

interface SensitivePathCase {
  path: string
  blockClipExpected: boolean
  clipRelayExpected: boolean
  policyNote: string
}

interface BlockClipVectorFile {
  schemaVersion: number
  checksumAlgorithm: string
  checksum: string
  description: string
  cases: BlockClipVectorCase[]
  sensitivePathCases: SensitivePathCase[]
}

function computeCanonicalChecksum(doc: BlockClipVectorFile): string {
  let buf = `schemaVersion=${doc.schemaVersion}\n`
  for (const c of doc.cases) {
    buf += 'CASE\n'
    buf += `name=${c.name}\n`
    if (c.producerInputs === null) {
      buf += 'producerInputs=none\n'
    } else {
      buf += `producerInputs=${c.producerInputs.length}\n`
      for (const inp of c.producerInputs) {
        buf += `INPUT\0${inp.relativePath}\0${inp.isBinary}\0${inp.language ?? ''}\0${inp.lineRange ?? ''}\0${inp.content ?? ''}\n`
      }
    }
    buf += `blockClipText=${c.blockClipText}\n`
    buf += `expectedRustEmpty=${Boolean(c.expectedRustEmpty)}\n`
    buf += `expectedFiles=${c.expectedFiles.length}\n`
    for (const ef of c.expectedFiles) {
      buf += `FILE\0${ef.relativePath}\0${ef.isBinary}\0${ef.language}\0${ef.snippetCount}\0${ef.isSensitive}\0${ef.content}\n`
    }
  }
  for (const item of doc.sensitivePathCases) {
    buf += `SENSITIVE\0${item.path}\0${item.blockClipExpected}\0${item.clipRelayExpected}\n`
  }
  return crypto.createHash('sha256').update(buf, 'utf8').digest('hex')
}

describe('Cross-Repo BlockClip Golden Vectors (TypeScript Parser)', () => {
  const vecPath = path.resolve(process.cwd(), 'protocol/vectors/blockclip-vectors.json')
  const vectors = JSON.parse(fs.readFileSync(vecPath, 'utf8')) as BlockClipVectorFile

  it('validates golden vector schema version and canonical SHA-256 checksum', () => {
    assert.equal(vectors.schemaVersion, 1)
    assert.equal(vectors.checksumAlgorithm, 'sha256-canonical-v1')
    assert.equal(computeCanonicalChecksum(vectors), vectors.checksum)
    assert.ok(vectors.cases.length >= 7)
    assert.ok(vectors.sensitivePathCases.length >= 10)
  })

  it('matches parsed and merged files for every golden BlockClip vector', () => {
    for (const tc of vectors.cases) {
      const parsed = parseBlockClipText(tc.blockClipText)
      const merged = mergeParsedFiles(parsed)

      if (tc.expectedRustEmpty && tc.expectedFiles.length > 0) {
        const probe = estimateBlockClipForChat(tc.blockClipText)
        assert.equal(probe.match, false, `prose guard chat probe should reject ${tc.name}`)
      }

      assert.equal(merged.length, tc.expectedFiles.length, `file count mismatch for ${tc.name}`)
      for (let i = 0; i < tc.expectedFiles.length; i++) {
        const actual = merged[i]
        const expected = tc.expectedFiles[i]
        assert.equal(actual.relativePath, expected.relativePath, `relativePath mismatch in ${tc.name}[${i}]`)
        assert.equal(actual.language, expected.language, `language mismatch in ${tc.name}[${i}]`)
        assert.equal(actual.isBinary, expected.isBinary, `isBinary mismatch in ${tc.name}[${i}]`)
        assert.equal(actual.snippetCount, expected.snippetCount, `snippetCount mismatch in ${tc.name}[${i}]`)
        assert.equal(actual.isSensitive, expected.isSensitive, `isSensitive mismatch in ${tc.name}[${i}]`)
        assert.equal(actual.content, expected.content, `content mismatch in ${tc.name}[${i}]`)
      }
    }
  })

  it('matches ClipRelay sensitive-path policy for every golden sensitivePathCase', () => {
    for (const sp of vectors.sensitivePathCases) {
      assert.equal(
        isSensitivePath(sp.path),
        sp.clipRelayExpected,
        `isSensitivePath(${sp.path}) mismatch (${sp.policyNote})`
      )
    }
  })
})
