import { useEffect, useMemo, useState } from 'react'

import { getMcpStatus, regenerateMcpToken, runMcpSelftest, type McpSelftest, type McpStatus } from '../../api/mcp'
import { getSettings } from '../../api/settings'
import { LoadingSpinner } from '../../icons'
import { alert, confirm } from '../../utils/platform'
import { Section } from './SettingsFields'

const BTN_PRIMARY =
  'px-3 py-1.5 text-xs font-medium text-white bg-blue-600 hover:bg-blue-700 disabled:opacity-40 disabled:cursor-not-allowed rounded-lg transition-colors'
const BTN_SECONDARY =
  'px-3 py-1.5 text-xs font-medium text-blue-600 dark:text-blue-400 bg-blue-50 dark:bg-blue-900/30 hover:bg-blue-100 dark:hover:bg-blue-900/50 disabled:opacity-40 disabled:cursor-not-allowed rounded-lg transition-colors'

function prettySelftest(result: McpSelftest): string {
  try {
    return JSON.stringify(JSON.parse(result.output), null, 2)
  } catch {
    return result.output.trim() || result.stderr.trim()
  }
}

/**
 * 设置页「MCP」——状态、客户端配置、自检与令牌轮换。
 *
 * 刻意不做的事：
 * - 不回显 `mcp_api_token`（后端只返回“已生成”）；sidecar 自己从 config.json 读。
 * - 不把 token 写进复制的客户端配置；配置只有可执行文件路径 + 端口覆盖。
 * - 不假设 MCP 需要常驻：它由客户端按需拉起，但主程序必须运行且 Web API 已启用。
 */
export function McpTab() {
  const [status, setStatus] = useState<McpStatus | null>(null)
  const [settings, setSettings] = useState<Record<string, string> | null>(null)
  const [error, setError] = useState<string | null>(null)
  const [selftest, setSelftest] = useState<McpSelftest | null>(null)
  const [busy, setBusy] = useState(false)
  const [copied, setCopied] = useState(false)

  const load = async () => {
    try {
      const [nextStatus, nextSettings] = await Promise.all([getMcpStatus(), getSettings()])
      setStatus(nextStatus)
      setSettings(nextSettings)
      setError(null)
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e))
    }
  }

  useEffect(() => {
    void load()
  }, [])

  const port = Number(settings?.['web_api_port'] ?? '8443') || 8443
  const webEnabled = (settings?.['web_api_enabled'] ?? 'true') !== 'false'

  const clientConfig = useMemo(() => {
    if (!status) return ''
    const env = port === 8443 ? {} : { LS_WEB_API_URL: `https://127.0.0.1:${port}` }
    return JSON.stringify(
      {
        mcpServers: {
          'link-searcher': {
            command: status.binary.path,
            args: [],
            env,
          },
        },
      },
      null,
      2,
    )
  }, [status, port])

  const copyConfig = async () => {
    if (!clientConfig) return
    try {
      await navigator.clipboard.writeText(clientConfig)
      setCopied(true)
      setTimeout(() => setCopied(false), 1500)
    } catch (e) {
      await alert(`复制失败：${e instanceof Error ? e.message : String(e)}`)
    }
  }

  const runTest = async () => {
    setBusy(true)
    try {
      setSelftest(await runMcpSelftest())
    } catch (e) {
      setSelftest({ ok: false, output: '', stderr: e instanceof Error ? e.message : String(e) })
    } finally {
      setBusy(false)
    }
  }

  const rotate = async () => {
    const ok = await confirm(
      '重新生成 MCP 只读令牌？已配置的 MCP 客户端会暂时 401，需要重启客户端。',
      '重新生成 MCP 令牌',
    )
    if (!ok) return
    setBusy(true)
    try {
      await regenerateMcpToken()
      await load()
      setSelftest(null)
    } catch (e) {
      await alert(`重新生成失败：${e instanceof Error ? e.message : String(e)}`)
    } finally {
      setBusy(false)
    }
  }

  if (error) {
    return (
      <Section title="MCP 服务端">
        <p className="text-sm text-red-600 dark:text-red-400">{error}</p>
      </Section>
    )
  }

  if (!status) {
    return (
      <div className="flex items-center justify-center h-40">
        <LoadingSpinner className="size-6 text-blue-500" />
      </div>
    )
  }

  const binary = status.binary

  return (
    <div className="space-y-6">
      <Section title="MCP 服务端">
        <div className="text-sm text-gray-700 dark:text-gray-300 space-y-2">
          <div className="flex flex-wrap gap-x-2">
            <span className="text-gray-500 dark:text-gray-400">只读令牌：</span>
            <span className={status.configured ? 'text-green-600 dark:text-green-400' : 'text-red-600 dark:text-red-400'}>
              {status.configured ? '已生成（不回显）' : '未生成'}
            </span>
          </div>
          <div className="break-all">
            <span className="text-gray-500 dark:text-gray-400">Sidecar：</span>
            <span className="font-mono">{binary.path}</span>
            <span className={binary.exists ? 'text-green-600 dark:text-green-400' : 'text-red-600 dark:text-red-400'}>
              {binary.exists ? '（存在）' : '（缺失）'}
            </span>
          </div>
          <div className="text-xs text-gray-500 dark:text-gray-400">
            版本 {binary.version} · 解析方式 {binary.source}
          </div>
          {!webEnabled && (
            <div className="p-3 bg-amber-50 dark:bg-amber-900/20 border border-amber-200 dark:border-amber-900 rounded-lg text-sm text-amber-700 dark:text-amber-400">
              Web API 已被关闭；MCP 无法连接。请先在「系统 → Web API」中启用并重启应用。
            </div>
          )}
          {!binary.exists && (
            <div className="p-3 bg-red-50 dark:bg-red-900/20 border border-red-200 dark:border-red-900 rounded-lg text-sm text-red-700 dark:text-red-400">
              Sidecar 缺失：请重新安装，或在开发环境运行 <span className="font-mono">npm run sidecar</span>。
            </div>
          )}
          <div className="p-3 bg-gray-50 dark:bg-gray-900 border border-gray-200 dark:border-gray-800 rounded-lg text-sm">
            无需单独启动 MCP 服务；由客户端按需拉起。但使用 MCP 时 <b>Link-Searcher 主程序必须保持运行</b>，
            且 Web API 必须已启用。
          </div>
        </div>
      </Section>

      <Section title="客户端配置">
        <p className="text-xs text-gray-500 dark:text-gray-400 mb-2">
          复制到 Claude Desktop / Cursor / LM Studio 等客户端的 MCP 配置中。
          不包含令牌（sidecar 自行读取 config.json）。
        </p>
        <pre className="p-3 bg-gray-50 dark:bg-gray-900 border border-gray-200 dark:border-gray-800 rounded-lg text-xs font-mono overflow-x-auto whitespace-pre">
          {clientConfig}
        </pre>
        <div className="flex gap-2 mt-2">
          <button type="button" className={BTN_SECONDARY} onClick={copyConfig} disabled={!binary.exists}>
            {copied ? '已复制' : '复制配置'}
          </button>
          <button type="button" className={BTN_SECONDARY} onClick={() => void load()} disabled={busy}>
            刷新状态
          </button>
        </div>
        {port !== 8443 && (
          <p className="text-xs text-gray-500 dark:text-gray-400 mt-2">
            已检测到非默认端口 {port}，配置中自动加入 <span className="font-mono">LS_WEB_API_URL</span>。
          </p>
        )}
      </Section>

      <Section title="自检与令牌">
        <div className="flex gap-2 flex-wrap">
          <button type="button" className={BTN_PRIMARY} onClick={runTest} disabled={busy || !binary.exists}>
            运行自检
          </button>
          <button type="button" className={BTN_SECONDARY} onClick={rotate} disabled={busy}>
            重新生成只读令牌
          </button>
        </div>
        {selftest && (
          <div className="mt-3">
            <div className={`text-sm mb-2 ${selftest.ok ? 'text-green-600 dark:text-green-400' : 'text-red-600 dark:text-red-400'}`}>
              {selftest.ok ? '自检通过' : '自检失败'}
            </div>
            <pre className="p-3 bg-gray-50 dark:bg-gray-900 border border-gray-200 dark:border-gray-800 rounded-lg text-xs font-mono overflow-x-auto whitespace-pre-wrap">
              {prettySelftest(selftest)}
            </pre>
          </div>
        )}
        <div className="mt-4 p-3 bg-amber-50 dark:bg-amber-900/20 border border-amber-200 dark:border-amber-900 rounded-lg text-sm text-amber-700 dark:text-amber-400">
          Link-Searcher 不会主动上传文档。MCP 工具返回的内容会交给你配置的客户端模型处理；
          若客户端使用云端模型，这些内容可能会离开本机。
        </div>
      </Section>
    </div>
  )
}
