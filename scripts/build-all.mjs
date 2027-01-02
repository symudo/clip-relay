import * as fs from 'node:fs/promises'
import * as path from 'node:path'
import { fileURLToPath } from 'node:url'
import * as esbuild from 'esbuild'

const __dirname = path.dirname(fileURLToPath(import.meta.url))
const rootDir = path.resolve(__dirname, '..')
const args = new Set(process.argv.slice(2))
const production = args.has('--production')
const onlyArg = process.argv.find((a) => a.startsWith('--only='))?.slice('--only='.length) || 'all'

async function copyDir(src, dst) {
  await fs.mkdir(dst, { recursive: true })
  const entries = await fs.readdir(src, { withFileTypes: true })
  for (const ent of entries) {
    const s = path.join(src, ent.name)
    const d = path.join(dst, ent.name)
    if (ent.isDirectory()) {
      await copyDir(s, d)
    } else {
      await fs.copyFile(s, d)
    }
  }
}

async function buildVsCode() {
  const outDir = path.join(rootDir, 'ide-plugins', 'vscode', 'dist')
  await fs.mkdir(outDir, { recursive: true })
  await esbuild.build({
    entryPoints: [path.join(rootDir, 'ide-plugins', 'vscode', 'src', 'extension.ts')],
    bundle: true,
    format: 'cjs',
    minify: production,
    sourcemap: !production,
    sourcesContent: false,
    platform: 'node',
    target: 'node18',
    outfile: path.join(outDir, 'extension.js'),
    external: ['vscode'],
    logLevel: 'warning'
  })
  console.log('[build] VS Code plugin -> ide-plugins/vscode/dist/extension.js')
}

async function buildExtensionTarget(target) {
  const extRoot = path.join(rootDir, 'browser-extension')
  const outDir = path.join(extRoot, 'dist', target)
  await fs.rm(outDir, { recursive: true, force: true })
  await fs.mkdir(path.join(outDir, 'sidepanel'), { recursive: true })

  await esbuild.build({
    entryPoints: [path.join(extRoot, 'src', 'background', 'index.ts')],
    bundle: true,
    format: 'esm',
    platform: 'browser',
    target: 'es2022',
    minify: production,
    sourcemap: !production,
    outfile: path.join(outDir, 'background.js'),
    logLevel: 'warning'
  })

  await esbuild.build({
    entryPoints: [path.join(extRoot, 'src', 'content', 'index.ts')],
    bundle: true,
    format: 'iife',
    platform: 'browser',
    target: 'es2022',
    minify: production,
    sourcemap: !production,
    outfile: path.join(outDir, 'content.js'),
    logLevel: 'warning'
  })

  await esbuild.build({
    entryPoints: [path.join(extRoot, 'src', 'sidepanel', 'main.ts')],
    bundle: true,
    format: 'esm',
    platform: 'browser',
    target: 'es2022',
    minify: production,
    sourcemap: !production,
    outfile: path.join(outDir, 'sidepanel', 'main.js'),
    logLevel: 'warning'
  })

  await fs.copyFile(path.join(extRoot, 'manifests', `manifest.${target}.json`), path.join(outDir, 'manifest.json'))
  await fs.copyFile(path.join(extRoot, 'src', 'sidepanel', 'index.html'), path.join(outDir, 'sidepanel', 'index.html'))
  await fs.copyFile(path.join(extRoot, 'src', 'sidepanel', 'styles.css'), path.join(outDir, 'sidepanel', 'styles.css'))
  await copyDir(path.join(extRoot, 'icons'), path.join(outDir, 'icons'))
  console.log(`[build] Browser Extension (${target}) -> browser-extension/dist/${target}`)
}

async function buildTests() {
  const outDir = path.join(rootDir, 'out', 'tests')
  await fs.rm(outDir, { recursive: true, force: true })
  await fs.mkdir(outDir, { recursive: true })

  const testFiles = [
    path.join(rootDir, 'test', 'protocol-and-crosslang.test.ts'),
    path.join(rootDir, 'test', 'blockclip-vectors.test.ts'),
    path.join(rootDir, 'test', 'secret-scanner.test.ts'),
    path.join(rootDir, 'test', 'archive-reassembly-store.test.ts'),
    path.join(rootDir, 'test', 'native-bridge.test.ts'),
    path.join(rootDir, 'test', 'site-adapters.test.ts'),
    path.join(rootDir, 'test', 'browserApi.test.ts'),
    path.join(rootDir, 'test', 'overlay.test.ts'),
    path.join(rootDir, 'test', 'error-recovery.test.ts'),
    path.join(rootDir, 'test', 'tab-status.test.ts'),
    path.join(rootDir, 'test', 'workbench-clear-undo.test.ts'),
    path.join(rootDir, 'test', 'workbench-store.test.ts'),
    path.join(rootDir, 'test', 'local-library-controller.test.ts'),
    path.join(rootDir, 'test', 'sidepanel-plain-text-controller.test.ts'),
    path.join(rootDir, 'test', 'delivery.test.ts'),
    path.join(rootDir, 'test', 'content-paste.test.ts'),
    path.join(rootDir, 'test', 'sidepanel-a11y.test.ts'),
    path.join(rootDir, 'test', 'background-sender-auth.test.ts'),
    path.join(rootDir, 'ide-plugins', 'vscode', 'src', 'test', 'formatter.test.ts'),
    path.join(rootDir, 'ide-plugins', 'vscode', 'src', 'test', 'clipStackStore.test.ts'),
    path.join(rootDir, 'ide-plugins', 'vscode', 'src', 'test', 'ignoreUtils.test.ts'),
    path.join(rootDir, 'ide-plugins', 'vscode', 'src', 'test', 'targetCollector.test.ts'),
    path.join(rootDir, 'ide-plugins', 'vscode', 'src', 'test', 'extensionSymlink.test.ts'),
    path.join(rootDir, 'ide-plugins', 'vscode', 'src', 'test', 'vscodeFileUtils.test.ts'),
    path.join(rootDir, 'ide-plugins', 'vscode', 'src', 'test', 'relayPipeClient.test.ts'),
    path.join(rootDir, 'ide-plugins', 'vscode', 'src', 'test', 'stackEntryBuilder.test.ts'),
    path.join(rootDir, 'ide-plugins', 'vscode', 'src', 'test', 'l10nBundle.test.ts'),
    path.join(rootDir, 'ide-plugins', 'vscode', 'src', 'test', 'clipStackManager.test.ts')
  ]

  for (const tf of testFiles) {
    const base = path.basename(tf, '.ts')
    await esbuild.build({
      entryPoints: [tf],
      bundle: true,
      format: 'cjs',
      platform: 'node',
      target: 'node20',
      sourcemap: true,
      external: ['vscode'],
      outfile: path.join(outDir, `${base}.cjs`),
      logLevel: 'warning'
    })
  }
  console.log(`[build] Tests -> out/tests/ (${testFiles.length} suites)`)
}

async function main() {
  if (onlyArg === 'all' || onlyArg === 'vscode') {
    await buildVsCode()
  }
  if (onlyArg === 'all' || onlyArg === 'ext') {
    await buildExtensionTarget('chrome')
    await buildExtensionTarget('firefox')
  }
  if (onlyArg === 'tests') {
    await buildTests()
  }
}

main().catch((err) => {
  console.error(err)
  process.exit(1)
})
