import { MASKED_SECRET } from '../../api/settings'

export function maskApiKey(key: string): string {
  if (!key) return ''
  // Web API 不回显密钥：GET 返回哨兵，这里显示成可读文案而不是"****HANGED"。
  if (key === MASKED_SECRET) return '（已设置，不回显）'
  return key.length <= 4 ? '****' : `****${key.slice(-4)}`
}

export function filterGuide(guide: string): string {
  const platform = navigator.platform.startsWith('Mac') ? 'macOS'
    : navigator.platform.startsWith('Win') ? 'Windows'
    : 'Linux'
  const prefix = `${platform}:`
  const line = guide.split('\n').find(l => l.startsWith(prefix))
  return line ? line.slice(prefix.length).trimStart() : guide
}

export function formatSize(bytes: number): string {
  if (bytes === 0) return '0 B'
  const units = ['B', 'KB', 'MB', 'GB', 'TB']
  const i = Math.floor(Math.log(bytes) / Math.log(1024))
  return `${(bytes / Math.pow(1024, i)).toFixed(i === 0 ? 0 : 1)} ${units[i]}`
}
