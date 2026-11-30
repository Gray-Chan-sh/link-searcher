#!/usr/bin/env node
// Verify that `link-searcher-mcp` really made it into the built bundles.
//
// Usage (after `tauri build --target <triple>`):
//   node scripts/verify-sidecar-bundles.mjs --target x86_64-unknown-linux-gnu
//   node scripts/verify-sidecar-bundles.mjs --target aarch64-apple-darwin
//
// Checks:
// - sidecar next to the built main executable;
// - macOS: `<app>.app/Contents/MacOS/link-searcher-mcp` exists and is executable;
// - Linux: deb/rpm contain the sidecar under /usr/bin; AppImage squashfs has usr/bin sidecar;
// - Windows: MSI/NSIS bundle directory exists (release exe sidecar already checked).
//
// Exit code 1 with an actionable message on failure.

import { execFileSync } from 'node:child_process'
import {
  chmodSync,
  existsSync,
  mkdtempSync,
  readdirSync,
  rmSync,
  statSync,
} from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

function argValue(key) {
  const i = process.argv.indexOf(key)
  return i >= 0 ? process.argv[i + 1] : undefined
}

const target = (argValue('--target') || process.env.SIDECAR_TARGET || '').trim()
if (!target) {
  console.error('[verify-sidecar] 需要 --target <triple> 或 SIDECAR_TARGET')
  process.exit(1)
}

const tripleRoot = join('src-tauri', 'target', target, 'release')
// Local host builds (`tauri build` without --target) live under target/release.
const root = existsSync(tripleRoot) ? tripleRoot : join('src-tauri', 'target', 'release')
const exe = process.platform === 'win32' ? 'link-searcher-mcp.exe' : 'link-searcher-mcp'
const sidecar = join(root, exe)
const problems = []
const ok = []

function check(cond, message) {
  if (cond) ok.push(message)
  else problems.push(message)
}

check(existsSync(sidecar), `release 目录存在 sidecar：${sidecar}`)
if (existsSync(sidecar)) {
  check(statSync(sidecar).size > 0, `sidecar 非空（${statSync(sidecar).size} B）`)
}

function list(dir, filter) {
  if (!existsSync(dir)) return []
  return readdirSync(dir).filter(filter).map((name) => join(dir, name))
}

if (process.platform === 'darwin') {
  const apps = list(join(root, 'bundle', 'macos'), (n) => n.endsWith('.app'))
  check(apps.length > 0, '找到 macOS .app bundle')
  for (const app of apps) {
    const inner = join(app, 'Contents', 'MacOS', 'link-searcher-mcp')
    check(existsSync(inner), `.app 内含 sidecar：${inner}`)
    if (existsSync(inner)) {
      check((statSync(inner).mode & 0o111) !== 0, `.app sidecar 可执行：${inner}`)
    }
  }
}

if (process.platform === 'linux') {
  const debs = list(join(root, 'bundle', 'deb'), (n) => n.endsWith('.deb'))
  check(debs.length > 0, '找到 .deb 包')
  for (const deb of debs) {
    try {
      const listing = execFileSync('dpkg-deb', ['-c', deb], { encoding: 'utf8' })
      check(
        listing.split('\n').some((line) => line.trim().endsWith('/link-searcher-mcp')),
        `deb 内含 /usr/bin/link-searcher-mcp：${deb}`,
      )
    } catch (e) {
      problems.push(`dpkg-deb 检查失败（${deb}）：${e.message}`)
    }
  }

  const rpms = list(join(root, 'bundle', 'rpm'), (n) => n.endsWith('.rpm'))
  for (const rpm of rpms) {
    try {
      const listing = execFileSync('rpm', ['-qlp', rpm], { encoding: 'utf8' })
      check(
        listing.split('\n').some((line) => line.trim().endsWith('/link-searcher-mcp')),
        `rpm 内含 link-searcher-mcp：${rpm}`,
      )
    } catch (e) {
      problems.push(`rpm 检查失败（${rpm}）：${e.message}`)
    }
  }

  const appimages = list(join(root, 'bundle', 'appimage'), (n) => n.endsWith('.AppImage'))
  check(appimages.length > 0, '找到 .AppImage')
  for (const appimage of appimages) {
    const dir = mkdtempSync(join(tmpdir(), 'ls-appimage-'))
    try {
      chmodSync(appimage, 0o755)
      execFileSync(appimage, ['--appimage-extract'], { cwd: dir, stdio: 'ignore' })
      const inner = join(dir, 'squashfs-root', 'usr', 'bin', 'link-searcher-mcp')
      check(existsSync(inner), `AppImage 内含 usr/bin/link-searcher-mcp：${appimage}`)
    } catch (e) {
      problems.push(`AppImage 解包失败（${appimage}）：${e.message}`)
    } finally {
      rmSync(dir, { recursive: true, force: true })
    }
  }
}

if (process.platform === 'win32') {
  const msi = list(join(root, 'bundle', 'msi'), (n) => n.endsWith('.msi'))
  const nsis = list(join(root, 'bundle', 'nsis'), (n) => n.endsWith('.exe'))
  check(msi.length + nsis.length > 0, '找到 MSI 或 NSIS 安装包')
}

for (const line of ok) console.log(`  OK  ${line}`)
for (const line of problems) console.error(`  FAIL ${line}`)

if (problems.length > 0) {
  console.error(`\n[verify-sidecar] ${problems.length} 项失败（target=${target}）`)
  process.exit(1)
}
console.log(`\n[verify-sidecar] 全部通过（target=${target}）`)
