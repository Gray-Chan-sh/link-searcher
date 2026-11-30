import * as client from './client'

export interface McpBinaryInfo {
  path: string
  exists: boolean
  version: string
  source: string
}

export interface McpStatus {
  configured: boolean
  binary: McpBinaryInfo
}

export interface McpSelftest {
  ok: boolean
  output: string
  stderr: string
}

export async function getMcpStatus(): Promise<McpStatus> {
  return client.invoke<McpStatus>('mcp_status')
}

export async function runMcpSelftest(): Promise<McpSelftest> {
  return client.invoke<McpSelftest>('mcp_selftest')
}

export async function regenerateMcpToken(): Promise<{ ok: boolean }> {
  return client.invoke<{ ok: boolean }>('regenerate_mcp_token')
}
