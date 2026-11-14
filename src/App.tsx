import { useEffect, useState } from 'react'
import { Routes, Route, NavLink, useNavigate } from 'react-router-dom'
import { useTheme } from './theme/useTheme'
import { useI18n } from './i18n'
import { alert, isTauri, getToken, setToken } from './utils/platform'
import { invoke } from './api/client'
import type { SessionDeniedDetail } from './api/client'
import { getSetupStatus } from './api/settings'
import {
  SearchIcon, FolderIcon, ActivityIcon, GearIcon, FileTextIcon,
  SunIcon, MoonIcon, MonitorIcon,
} from './icons'
import { getSettings, updateSettings } from './api/settings'
import SearchPage from './pages/SearchPage'
import DirManager from './pages/DirManager'
import IndexStatus from './pages/IndexStatus'
import Settings from './pages/Settings'
import LogViewer from './pages/LogViewer'
import FileTypes from './pages/FileTypes'
import Browse from './pages/Browse'
import AiChat from './pages/AiChat'
import Quality from './pages/Quality'
import StatusBar from './components/StatusBar'
import MobileNav from './components/MobileNav'
import MobileHeader from './components/MobileHeader'
import ToastContainer from './components/ToastContainer'
import { ErrorBoundary } from './components/ErrorBoundary'
import SetupWizard from './components/SetupWizard'
import { SETUP_WIZARD_EVENT } from './utils/setupWizard'

export default function App() {
  const { theme, setTheme } = useTheme()
  const { t } = useI18n()
  const navigate = useNavigate()
  const [showTokenDialog, setShowTokenDialog] = useState(false)
  const [tokenInput, setTokenInput] = useState('')
  const [setupPending, setSetupPending] = useState(false)
  const [depsMissingCount, setDepsMissingCount] = useState(0)

  useEffect(() => {
    const urlToken = new URLSearchParams(window.location.search).get('token')
    if (urlToken) {
      setToken(urlToken)
      const url = new URL(window.location.href)
      url.searchParams.delete('token')
      window.history.replaceState({}, '', url.toString())
    }
  }, [])

  const needsToken = !isTauri() && !getToken()
  const [authFailed, setAuthFailed] = useState(false)
  // 单用户会话被他人持有（403）时的遮罩信息。
  const [sessionDenied, setSessionDenied] = useState<SessionDeniedDetail | null>(null)

  // 会话被占：client.ts 在 403 时派发 session-denied。
  useEffect(() => {
    if (isTauri()) return
    const onDenied = (e: Event) => {
      setSessionDenied((e as CustomEvent<SessionDeniedDetail>).detail ?? {})
    }
    window.addEventListener('session-denied', onDenied)
    return () => window.removeEventListener('session-denied', onDenied)
  }, [])

  // 心跳：每 30s 续租一次会话（SSE 长连接期间没有普通请求，不心跳会被超时回收）。
  // 也用于自动恢复：持有方超时退出后，下一次心跳成功即撤掉被占遮罩。
  useEffect(() => {
    if (isTauri()) return
    const id = window.setInterval(() => {
      if (!getToken()) return
      invoke('web_session_ping')
        .then(() => setSessionDenied(null))
        .catch(() => { /* 401/403 已由 client.ts 派发事件，无需重复处理 */ })
    }, 30000)
    return () => window.clearInterval(id)
  }, [])

  const retrySession = () => {
    invoke('web_session_ping')
      .then(() => setSessionDenied(null))
      .catch(() => { /* 仍被占：保持遮罩 */ })
  }

  useEffect(() => {
    if (isTauri()) return
    const onAuthFailed = () => setAuthFailed(true)
    window.addEventListener('auth-failed', onAuthFailed)
    if (!getToken()) return
    import('./api/settings')
      .then(m => m.getSettings())
      .then(() => setAuthFailed(false))
      .catch(() => setAuthFailed(true))
    return () => window.removeEventListener('auth-failed', onAuthFailed)
  }, [])
  // Change the *server-side* token (already authenticated): rotate with the
  // current token as authorization, then adopt the new one.
  const handleSaveToken = async () => {
    const trimmed = tokenInput.trim()
    if (!trimmed) return
    try {
      await invoke('update_token', { token: trimmed })
      setToken(trimmed)
      setShowTokenDialog(false)
      setAuthFailed(false)
      window.location.reload()
    } catch (e) {
      alert(e instanceof Error ? e.message : 'Token 更新失败')
    }
  }

  // Log in with the token issued by the desktop app: only store it locally and
  // reload — the server token cannot (and must not) be set unauthenticated.
  const handleLoginToken = () => {
    const trimmed = tokenInput.trim()
    if (!trimmed) return
    setToken(trimmed)
    window.location.reload()
  }

  const navItems = [
    { to: '/', label: t('search'), icon: SearchIcon },
    { to: '/chat', label: t('ai_chat'), icon: FileTextIcon },
    { to: '/browse', label: t('browse'), icon: FolderIcon },
    { to: '/directories', label: t('directories'), icon: FolderIcon },
    { to: '/index', label: t('index_status'), icon: ActivityIcon },
    { to: '/quality', label: t('quality_page_title'), icon: ActivityIcon },
    { to: '/logs', label: t('logs'), icon: FileTextIcon },
    { to: '/file-types', label: t('file_types'), icon: FileTextIcon },
    { to: '/settings', label: t('settings'), icon: GearIcon },
  ] as const

  useEffect(() => {
    if (localStorage.getItem('onboarding_completed') === 'true') return
    if (sessionStorage.getItem('setup_prompt_skipped') === '1') return
    getSettings().then(s => {
      if (s['onboarding_done'] !== 'true') {
        setSetupPending(true)
      }
    }).catch(() => {
      if (localStorage.getItem('onboarding_completed') !== 'true') {
        setSetupPending(true)
      }
    })
  }, [])

  // MCP plugin — bridge DOM events for AI agent interaction.
  // Re-register on visibility change / pageshow: webview reloads (HMR, SwiftUI
  // reparenting) drop the listener registry, so re-setup keeps the socket alive.
  useEffect(() => {
    if (!isTauri()) return
    let disposed = false
    const setupMcp = () => {
      import('tauri-plugin-mcp').then(({ setupPluginListeners }) => {
        if (!disposed) setupPluginListeners().catch(() => {})
      })
    }
    setupMcp()
    const rearm = () => setupMcp()
    window.addEventListener('pageshow', rearm)
    window.addEventListener('focus', rearm)
    document.addEventListener('visibilitychange', rearm)
    return () => {
      disposed = true
      window.removeEventListener('pageshow', rearm)
      window.removeEventListener('focus', rearm)
      document.removeEventListener('visibilitychange', rearm)
    }
  }, [])

  // First-run dependency gate (Tauri only). When recommended deps are missing
  // and the user hasn't dismissed this session, show the SetupWizard overlay.
  const checkSetup = () => {
    if (!isTauri()) return
    getSetupStatus()
      .then(s => {
        // `all_recommended_ready` already treats the single-choice BGE group as
        // satisfied if any dimension is installed — don't recompute the gate
        // from per-dep availability or a chosen 512/768 would be nagged for 1024.
        const missing = s.all_recommended_ready
          ? 0
          : s.deps.filter(d => d.recommended && !d.available).length
        setDepsMissingCount(missing)
        if (!s.all_recommended_ready && sessionStorage.getItem('setup_prompt_skipped') !== '1') {
          setSetupPending(true)
        }
      })
      .catch(() => {})
  }
  useEffect(() => {
    checkSetup()
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [])

  // Re-open the unified wizard from Settings ("run wizard again" button).
  useEffect(() => {
    const open = () => setSetupPending(true)
    window.addEventListener(SETUP_WIZARD_EVENT, open)
    return () => window.removeEventListener(SETUP_WIZARD_EVENT, open)
  }, [])

  const handleSetupDone = () => {
    setSetupPending(false)
    sessionStorage.setItem('setup_prompt_skipped', '1')
    localStorage.setItem('onboarding_completed', 'true')
    updateSettings({ onboarding_done: 'true' }).catch(() => {})
    checkSetup()
  }

  const goToDepCenter = () => {
    try {
      localStorage.setItem('settings_tab', JSON.stringify('deps'))
    } catch { /* ignore */ }
    navigate('/settings')
  }

  const cycleTheme = () => {
    setTheme(theme === 'light' ? 'dark' : theme === 'dark' ? 'system' : 'light')
  }

  const themeLabel = theme === 'light' ? t('light') : theme === 'dark' ? t('dark') : t('system')

  return (
    <ErrorBoundary>
      <div className="flex h-screen overflow-hidden bg-white dark:bg-gray-950 text-gray-900 dark:text-gray-100">
      <aside className="hidden lg:flex flex-col w-56 border-r border-gray-200 dark:border-gray-800 bg-gray-50 dark:bg-gray-900 shrink-0">
        <div className="px-5 py-4 border-b border-gray-200 dark:border-gray-800">
          <h1 className="text-lg font-semibold tracking-tight">{t('app_name')}</h1>
        </div>
        <nav className="flex-1 px-2 py-3 space-y-1">
          {navItems.map(({ to, label, icon: Icon }) => (
            <NavLink
              key={to}
              to={to}
              end={to === '/'}
              className={({ isActive }) =>
                `flex items-center gap-3 px-3 py-2 rounded-lg text-sm font-medium transition-colors ${
                  isActive
                    ? 'bg-gray-200 dark:bg-gray-800 text-gray-900 dark:text-gray-100'
                    : 'text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100 hover:bg-gray-100 dark:hover:bg-gray-800/50'
                }`
              }
            >
              <Icon className="size-4 shrink-0" />
              {label}
            </NavLink>
          ))}
        </nav>
        <div className="px-3 py-3 border-t border-gray-200 dark:border-gray-800">
          <button
            onClick={cycleTheme}
            className="flex items-center gap-3 w-full px-3 py-2 rounded-lg text-sm font-medium text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100 hover:bg-gray-100 dark:hover:bg-gray-800/50 transition-colors"
          >
            {theme === 'light' && <SunIcon className="size-4 shrink-0" />}
            {theme === 'dark' && <MoonIcon className="size-4 shrink-0" />}
            {theme === 'system' && <MonitorIcon className="size-4 shrink-0" />}
            {themeLabel}
          </button>
          {!isTauri() && (
            <button
              onClick={() => { setTokenInput(getToken()); setShowTokenDialog(true) }}
              className="flex items-center gap-3 w-full px-3 py-2 rounded-lg text-sm font-medium text-gray-500 dark:text-gray-400 hover:text-gray-900 dark:hover:text-gray-100 hover:bg-gray-100 dark:hover:bg-gray-800/50 transition-colors"
            >
              <span className="text-base">🔑</span>
              Token
            </button>
          )}
        </div>
      </aside>

      <div className="flex flex-col flex-1 min-w-0 pb-[calc(4rem+env(safe-area-inset-bottom))] lg:pb-0">
        <MobileHeader theme={theme} cycleTheme={cycleTheme} />
        {!setupPending && depsMissingCount > 0 && (
          <button
            onClick={goToDepCenter}
            className="shrink-0 flex items-center gap-2 px-4 py-1.5 text-xs font-medium text-amber-800 dark:text-amber-300 bg-amber-50 dark:bg-amber-900/30 border-b border-amber-200 dark:border-amber-900/40 hover:bg-amber-100 dark:hover:bg-amber-900/40 transition-colors text-left"
          >
            <span>⚠️</span>
            <span>{t('dep_missing_banner', { n: depsMissingCount })}</span>
          </button>
        )}
        <main className="flex-1 overflow-auto">
          <Routes>
            <Route index element={<SearchPage />} />
            <Route path="browse" element={<Browse />} />
            <Route path="directories" element={<DirManager />} />
            <Route path="index" element={<IndexStatus />} />
            <Route path="quality" element={<Quality />} />
            <Route path="logs" element={<LogViewer />} />
            <Route path="file-types" element={<FileTypes />} />
            <Route path="settings" element={<Settings />} />
            <Route path="chat" element={<AiChat />} />
          </Routes>
        </main>
        <StatusBar />
      </div>

      <MobileNav />

      {setupPending && <SetupWizard onDone={handleSetupDone} />}

      <ToastContainer />

      {showTokenDialog && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50" onClick={() => setShowTokenDialog(false)}>
          <div className="bg-white dark:bg-gray-800 rounded-xl p-6 shadow-xl max-w-sm w-full mx-4" onClick={e => e.stopPropagation()}>
            <h2 className="text-lg font-semibold mb-3 text-gray-900 dark:text-gray-100">Bearer Token</h2>
            <p className="text-sm text-gray-500 dark:text-gray-400 mb-3">修改 Token 后页面将自动刷新</p>
            <input
              type="text"
              value={tokenInput}
              onChange={e => setTokenInput(e.target.value)}
              onKeyDown={e => { if (e.key === 'Enter') handleSaveToken() }}
              placeholder="输入新的 Token"
              className="w-full px-3 py-2 text-sm border border-gray-300 dark:border-gray-600 rounded-lg bg-gray-50 dark:bg-gray-900 text-gray-900 dark:text-gray-100 font-mono focus:outline-none focus:ring-2 focus:ring-blue-500 mb-4"
              autoFocus
            />
            <div className="flex justify-end gap-2">
              <button onClick={() => setShowTokenDialog(false)} className="px-4 py-2 text-sm text-gray-500 dark:text-gray-400 hover:text-gray-700 dark:hover:text-gray-200">取消</button>
              <button onClick={() => { handleSaveToken(); setAuthFailed(false) }} className="px-4 py-2 text-sm bg-blue-600 text-white rounded-lg hover:bg-blue-700">保存并刷新</button>
            </div>
          </div>
        </div>
      )}

      {(needsToken || authFailed) && (
        <div className="fixed inset-0 z-50 flex items-center justify-center bg-black/50">
          <div className="bg-white dark:bg-gray-800 rounded-xl p-6 shadow-xl max-w-sm w-full mx-4">
            <h2 className="text-lg font-semibold mb-3 text-gray-900 dark:text-gray-100">
              {authFailed ? 'Token 无效' : '请输入 Token'}
            </h2>
            <p className="text-sm text-gray-500 dark:text-gray-400 mb-3">
              {authFailed ? '当前 Token 已失效，请输入正确的 Token' : '访问 Web API 需要认证 Token'}
            </p>
            <input
              type="text"
              value={tokenInput}
              onChange={e => setTokenInput(e.target.value)}
              onKeyDown={e => { if (e.key === 'Enter') handleLoginToken() }}
              placeholder="输入 Bearer Token"
              className="w-full px-3 py-2 text-sm border border-gray-300 dark:border-gray-600 rounded-lg bg-gray-50 dark:bg-gray-900 text-gray-900 dark:text-gray-100 font-mono focus:outline-none focus:ring-2 focus:ring-blue-500 mb-4"
              autoFocus
            />
            <div className="flex justify-end">
              <button onClick={handleLoginToken} className="px-4 py-2 text-sm bg-blue-600 text-white rounded-lg hover:bg-blue-700">确认</button>
            </div>
          </div>
        </div>
      )}
      {!isTauri() && sessionDenied && (
        <div className="fixed inset-0 z-[60] flex items-center justify-center bg-black/60">
          <div className="bg-white dark:bg-gray-800 rounded-xl p-6 shadow-xl max-w-md w-full mx-4">
            <h2 className="text-lg font-semibold mb-3 text-gray-900 dark:text-gray-100">
              {sessionDenied.session_ip
                ? `已由 ${sessionDenied.session_ip} 登录`
                : '会话已被占用'}
            </h2>
            <p className="text-sm text-gray-500 dark:text-gray-400 mb-2">
              本应用为单用户模式：同一时刻只允许一个 Web 会话，以来源 IP 识别身份。
            </p>
            <p className="text-sm text-gray-500 dark:text-gray-400 mb-4">
              {typeof sessionDenied.expires_in === 'number'
                ? `对方约 ${Math.ceil(sessionDenied.expires_in)} 秒无操作后自动释放，届时本页会自动重连；`
                : ''}
              也可在桌面端「设置 → Web API」中强制退出对方会话。
            </p>
            <div className="flex justify-end">
              <button
                onClick={retrySession}
                className="px-4 py-2 text-sm bg-blue-600 text-white rounded-lg hover:bg-blue-700"
              >
                立即重试
              </button>
            </div>
          </div>
        </div>
      )}
    </div>
    </ErrorBoundary>
  )
}
