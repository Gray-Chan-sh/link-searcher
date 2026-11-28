// Unified API client: routes invoke calls to Tauri IPC or HTTP fetch automatically.
import { isTauri, getApiBase, getToken } from '../utils/platform';

export type InvokeArgs = Record<string, unknown>;

interface HttpSpec {
  method: string;
  path?: string;
  body?: unknown;
  /** Server responds with an SSE stream that only *triggers* work; results arrive via the /api/events bridge. */
  sse?: boolean;
  transform?: (data: unknown, args: InvokeArgs) => unknown;
  paramMap?: Record<string, string>;
  dynamicPath?: (args: InvokeArgs) => string;
  /**
   * 显式放进 query 的参数（值取自 `args`）。用于**带 body / 非 GET-DELETE** 的请求 ——
   * 那种情况下上面的 `paramMap` 不生效（见 `invoke`），而个别端点要求参数**必须**在
   * query 上（如会话来源端 `origin`：服务端按它做跨端写入校验，放 body 不算数）。
   */
  query?: Record<string, unknown>;
}

type Mapping = HttpSpec | ((args: InvokeArgs) => HttpSpec);

function buildQuery(args: InvokeArgs, paramMap?: Record<string, string>): string {
  const parts: string[] = [];
  for (const [k, v] of Object.entries(args)) {
    if (v === undefined || v === null) continue;
    if (k === 'scope' || k === 'session') continue;
    const mappedKey = paramMap?.[k] ?? k;
    if (Array.isArray(v)) {
      // JSON array string: safe for paths containing commas; the server also
      // accepts the legacy comma-separated form.
      if (v.length > 0) parts.push(`${mappedKey}=${encodeURIComponent(JSON.stringify(v))}`);
      continue;
    }
    if (typeof v === 'object') continue;
    parts.push(`${mappedKey}=${encodeURIComponent(String(v))}`);
  }
  return parts.length ? '?' + parts.join('&') : '';
}

/** 由 mapping 里显式的 `query` 字段拼 query（跳过空值；与 `buildQuery` 无关）。 */
function buildExplicitQuery(query: Record<string, unknown>): string {
  const parts: string[] = [];
  for (const [k, v] of Object.entries(query)) {
    if (v === undefined || v === null || v === '') continue;
    parts.push(`${encodeURIComponent(k)}=${encodeURIComponent(String(v))}`);
  }
  return parts.length ? '?' + parts.join('&') : '';
}

// Command → HTTP endpoint mapping with response transformation.
// Mirrors src-tauri/src/webapi/routes/*.rs.
const MAPPINGS: Record<string, Mapping> = {
  // ── Search ──
  search: {
    method: 'GET', path: '/api/search',
    // ⚠️ 每个参数都要能到服务端：`semantic`（语义开关）与 `sortOrder` 曾因
    // 未映射/服务端未实现而**静默失效**（浏览器模式开关点了没变化）。
    // `sortOrder` → `sort_order` 是这里的映射；`semantic` 原样透传即可。
    paramMap: { query: 'q', pageSize: 'page_size', dirIds: 'dir_ids', dirPaths: 'dir_paths', extFilter: 'ext_filter', sortOrder: 'sort_order' },
  },
  suggest: { method: 'GET', path: '/api/suggest' },
  search_file_paths: { method: 'GET', path: '/api/search/paths' },
  search_tree_prune: { method: 'GET', path: '/api/search/tree-prune' },
  get_search_history: { method: 'GET', path: '/api/search/history' },
  clear_search_history: { method: 'DELETE', path: '/api/search/history' },
  refine_search: (a) => ({
    method: 'POST', path: '/api/search/refine',
    paramMap: { query: 'q', pageSize: 'page_size' },
    body: { query: a.query, file_ids: a.fileIds, page: a.page, page_size: a.pageSize },
  }),
  search_file_ids_only: () => ({
    method: 'GET', path: '/api/search/file-ids',
    paramMap: { query: 'q', dirIds: 'dir_ids', extFilter: 'ext_filter', dirPaths: 'dir_paths' },
  }),
  // ExportBody on the wire is snake_case (no serde rename on the server).
  export_search_results: (a) => ({
    method: 'POST', path: '/api/search/export',
    body: { query: a.query, dir_ids: a.dirIds, ext_filter: a.extFilter, format: a.format },
  }),
  get_file_type_stats: { method: 'GET', path: '/api/stats/file-types' },
  get_browse_file_types: { method: 'GET', path: '/api/stats/browse-types' },

  // ── Files ──
  list_files_db: { method: 'GET', path: '/api/files' },
  list_files: { method: 'GET', path: '/api/files/browse' },
  list_dir_entries: { method: 'GET', path: '/api/dir-entries' },
  get_file: (a) => ({ method: 'GET', path: `/api/files/${a.id}` }),
  get_duplicates: { method: 'GET', path: '/api/files', transform: () => [] },
  preview_file: (a) => ({ method: 'GET', path: `/api/files/${a.id}/preview` }),
  get_file_preview: (a) => ({ method: 'GET', path: `/api/files/${a.id}/preview` }),
  export_file_text: (a) => ({ method: 'GET', path: `/api/files/${a.id}/export`, query: { format: a.format } }),
  preview_file_by_path: { method: 'GET', path: '/api/files/preview-by-path' },
  // 服务端返回 `{ path: string|null }`；Tauri 命令直接返回字符串或 null。
  resolve_file_path: {
    method: 'GET', path: '/api/files/resolve-path',
    transform: (data) => (data as Record<string, unknown> | null)?.path ?? null,
  },
  download_files: { method: 'POST', path: '/api/files/download' },
  open_file: { method: 'POST', path: '/api/files/open' },
  // 桌面端专用（浏览器模式返回 501）：文件夹视图打开/定位尚未索引的文件
  open_path: (a) => ({ method: 'POST', path: '/api/files/open-path', body: { path: a.path } }),
  reveal_path: (a) => ({ method: 'POST', path: '/api/files/reveal-path', body: { path: a.path } }),
  reveal_in_folder: { method: 'POST', path: '/api/files/reveal' },

  // ── Index ──
  get_index_status: { method: 'GET', path: '/api/index/status', transform: (data) => {
    const d = data as Record<string, unknown>;
    return {
      total_files: d.total ?? 0,
      indexed: d.indexed ?? 0,
      pending: d.pending ?? 0,
      errors: d.failed ?? 0,
      ocred: 0,
      total_images: 0,
      last_scan: null,
      is_scanning: !!d.is_scanning,
      scan_delta: undefined,
      running_tasks: [],
      briefs: [],
      task_progress: [],
      load_level: (d.load_level as 'normal' | 'soft' | 'hard' | 'paused') ?? 'normal',
      load_page_window: (d.load_page_window as number) ?? 0,
      load_ocr_permits: (d.load_ocr_permits as number) ?? 0,
      load_doc_permits: (d.load_doc_permits as number) ?? 0,
      pending_audio_timeline: (d.pending_audio_timeline as number) ?? 0,
      audio_files: (d.audio_files as number) ?? 0,
    };
  }},
  check_index_health: { method: 'GET', path: '/api/index/health' },
  trigger_scan: { method: 'POST', path: '/api/scan/trigger' },
  cancel_scan: { method: 'POST', path: '/api/scan/cancel' },
  retry_failed_files: {
    method: 'POST', path: '/api/index/retry-failed',
    transform: (d) => (d as { reset?: number } | null)?.reset ?? 0,
  },
  // Server reads body field "file_id" (snake_case).
  reindex_file: (a) => ({ method: 'POST', path: '/api/reindex', body: { file_id: a.fileId } }),
  rebuild_index: { method: 'POST', path: '/api/index/rebuild' },
  reindex_files: (a) => ({ method: 'POST', path: '/api/index/reindex-batch', body: a }),
  restore_files: (a) => ({ method: 'POST', path: '/api/files/restore', body: a }),
  reextract_missing_content: (a) => ({ method: 'POST', path: '/api/index/reextract', body: a }),
  verify_index_content: (a) => ({ method: 'POST', path: '/api/index/verify', body: a }),
  get_index_errors: { method: 'GET', path: '/api/index/errors' },
  check_index_integrity: { method: 'GET', path: '/api/index/integrity' },
  backfill_embeddings: { method: 'POST', path: '/api/index/backfill-embeddings' },
  // 分批处理音频转写/时间轴：服务端读 body 的 limit / force / offset
  backfill_audio_timeline: (a) => ({
    method: 'POST',
    path: '/api/index/audio-timeline',
    body: { limit: a.limit ?? null, force: a.force ?? false, offset: a.offset ?? 0 },
  }),
  backfill_chunk_embeddings: { method: 'POST', path: '/api/index/backfill-chunk-embeddings' },
  check_embedding_consistency: { method: 'GET', path: '/api/index/embedding-consistency' },
  claim_legacy_embeddings: { method: 'POST', path: '/api/index/claim-legacy-embeddings' },
  rebuild_embeddings: { method: 'POST', path: '/api/index/rebuild-embeddings' },
  heal_index_integrity: { method: 'POST', path: '/api/index/heal' },

  // ── Dirs ──
  list_dirs: {
    method: 'GET', path: '/api/dirs',
    transform: (data) => (data as Record<string, unknown>)?.dirs ?? data ?? [],
  },
  add_dir: (a) => ({ method: 'POST', path: '/api/dirs', body: a }),
  remove_dir: (a) => ({
    method: 'DELETE', path: '/api/dirs',
    body: { id: a.id, purge: a.purge ?? false },
    // Both transports return the same report shape; the dialog only shows `message`.
    transform: (d) => (d as { message?: string } | null)?.message ?? '',
  }),
  update_dir: (a) => ({ method: 'PUT', path: '/api/dirs', body: a }),
  get_dir_tree: { method: 'GET', path: '/api/dirs/tree' },
  get_dir_children: { method: 'GET', path: '/api/dirs/children' },

  // ── AI ──
  ai_capabilities: { method: 'GET', path: '/api/ai/capabilities' },
  ask_documents: (a) => ({ method: 'POST', path: '/api/chat/ask', body: a }),
  summarize_file: (a) => ({ method: 'POST', path: '/api/ai/summarize', body: a }),
  smart_search: (a) => ({ method: 'POST', path: '/api/ai/smart-search', body: a }),
  conversation_ask: (a) => ({ method: 'POST', path: '/api/ai/conversation/ask', body: a }),
  // Stream variants trigger the work server-side and answer with an SSE frame
  // stream; chunks are delivered through the shared /api/events bridge, so we
  // fire the request and close the direct connection (see `sse` in invoke).
  smart_search_stream: (a) => ({ method: 'POST', path: '/api/ai/smart-search/stream', body: a, sse: true }),
  conversation_ask_stream: (a) => ({ method: 'POST', path: '/api/ai/conversation/ask/stream', body: a, sse: true }),
  test_ai_gateway: { method: 'GET', path: '/api/ai/gateways/test' },
  cancel_ai_request: (a) => ({ method: 'POST', path: '/api/ai/cancel', body: { session_id: a.sessionId ?? null } }),
  get_ai_events: { method: 'GET', path: '/api/ai/events', paramMap: { sessionId: 'session_id' } },
  get_turn_ai_events: { method: 'GET', path: '/api/ai/events/turn', paramMap: { sessionId: 'session_id', turnNumber: 'turn_number' } },

  // ── Chat sessions ──
  // `origin` 一律走显式 query：服务端按它判定「这条会话属于哪个端」，
  // 读写都校验（跨端写入会被拒，见 docs/LARK_BOT.md §5.5 阶段二）。
  // 桌面端走 IPC，多出来的 `origin` 会被按参数名逐个取值时忽略（Tauri `ipc/command.rs` 只 get(key)）。
  list_chat_sessions: (a) => ({
    method: 'GET', path: '/api/chat/sessions',
    query: { origin: a.origin },
    transform: (data) => (data as Record<string, unknown>)?.sessions ?? data ?? [],
  }),
  create_chat_session: (a) => ({
    method: 'POST', path: '/api/chat/sessions',
    query: { origin: a.origin },
    transform: (data) => (data as Record<string, unknown>)?.id,
  }),
  load_chat_session: (a) => ({
    method: 'GET', path: `/api/chat/sessions/${a.id}`,
    query: { origin: a.origin },
  }),
  delete_chat_session: (a) => ({
    method: 'DELETE', path: `/api/chat/sessions/${a.id}`,
    query: { origin: a.origin },
  }),
  save_chat_session: (a) => ({
    method: 'PUT',
    path: `/api/chat/sessions/${(a.session as Record<string, unknown> | undefined)?.id ?? a.id}`,
    query: { origin: a.origin },
    body: a,
  }),
  export_chat_session: (a) => ({
    method: 'POST', path: `/api/chat/sessions/${a.id}/export`,
    query: { origin: a.origin },
    body: { turns: a.turns },
    transform: (data) => (data as Record<string, unknown>)?.markdown,
  }),
  export_chat_session_json: (a) => ({
    method: 'POST', path: `/api/chat/sessions/${a.id}/export`,
    query: { origin: a.origin },
    body: { turns: a.turns },
    transform: (data) => (data as Record<string, unknown>)?.json,
  }),

  // ── Web session (单用户会话) ──
  web_session_status: { method: 'GET', path: '/api/session' },
  web_session_ping: { method: 'POST', path: '/api/session/ping' },
  web_session_logout: { method: 'POST', path: '/api/session/logout' },

  // ── Dependency center (依赖中心) ──
  get_setup_status: { method: 'GET', path: '/api/setup/status' },
  install_dep: (a) => ({ method: 'POST', path: '/api/setup/install', body: a }),
  cancel_dep_install: { method: 'POST', path: '/api/setup/cancel' },
  dep_install_status: { method: 'GET', path: '/api/setup/install-status' },
  check_dep_updates: { method: 'GET', path: '/api/setup/updates' },
  upgrade_dep: (a) => ({ method: 'POST', path: '/api/setup/upgrade', body: a }),
  rollback_dep: (a) => ({ method: 'POST', path: '/api/setup/rollback', body: a }),

  // ── Settings ──
  get_settings: { method: 'GET', path: '/api/settings' },
  update_settings: (a) => ({ method: 'PUT', path: '/api/settings', body: a }),
  update_token: (a) => ({ method: 'POST', path: '/api/auth/token', body: a }),
  get_version: { method: 'GET', path: '/api/version' },

  // ── Config / providers ──
  get_config: { method: 'GET', path: '/api/config' },
  // Server takes the ConfigInfo value directly, frontend wraps it as newConfig.
  update_config: (a) => ({ method: 'PUT', path: '/api/config', body: a.newConfig ?? a }),
  migrate_data: (a) => ({ method: 'POST', path: '/api/config/migrate', body: a }),
  restart_app: { method: 'POST', path: '/api/system/restart' },
  add_provider: (a) => ({ method: 'POST', path: '/api/config/providers', body: a }),
  update_provider: (a) => ({ method: 'PUT', path: `/api/config/providers/${a.id}`, body: a }),
  delete_provider: (a) => ({ method: 'DELETE', path: `/api/config/providers/${a.id}` }),
  refresh_provider_models: (a) => ({ method: 'POST', path: `/api/config/providers/${a.id}/refresh` }),
  set_active_model: (a) => ({ method: 'PUT', path: '/api/config/active-model', body: a }),
  preview_embedding_switch: {
    method: 'GET', path: '/api/config/embedding-switch-preview',
    paramMap: { modelId: 'model_id' },
  },
  // Server ignores the path id (Path(_id)); credentials travel in the body.
  test_provider: (a) => ({ method: 'POST', path: '/api/config/providers/-/test', body: a }),

  // ── Logs ──
  get_logs: { method: 'GET', path: '/api/logs' },
  clear_logs: { method: 'DELETE', path: '/api/logs' },
  list_session_logs: { method: 'GET', path: '/api/logs/sessions' },

  // ── Backup ──
  trigger_backup: { method: 'POST', path: '/api/backup/trigger' },
  get_backup_status: { method: 'GET', path: '/api/backup/status' },
  list_backups: { method: 'GET', path: '/api/backup/list' },
  export_backup: (a) => ({ method: 'POST', path: '/api/backup/export', body: a }),
  restore_from_zip: (a) => ({ method: 'POST', path: '/api/backup/restore-zip', body: a }),
  restore_backup: (a) => ({ method: 'POST', path: '/api/backup/restore', body: a }),
  delete_backup: (a) => ({ method: 'DELETE', path: `/api/backup/${encodeURIComponent(String(a.backupName))}` }),
  get_dead_dirs: { method: 'GET', path: '/api/backup/dead-dirs' },
  remap_dir: (a) => ({ method: 'POST', path: '/api/backup/remap', body: a }),
  remove_dir_with_files: (a) => ({ method: 'DELETE', path: `/api/backup/dir/${a.dirId}` }),

  // ── OCR ──
  check_tesseract: { method: 'GET', path: '/api/ocr/tesseract' },
  list_ocr_engines: { method: 'GET', path: '/api/ocr/engines' },
  test_ocr_engine: (a) => ({ method: 'POST', path: '/api/ocr/engines/test', body: a }),
  check_dependencies: { method: 'GET', path: '/api/ocr/dependencies' },
  get_file_type_support: { method: 'GET', path: '/api/ocr/file-type-support' },
  get_unsupported_ext_stats: { method: 'GET', path: '/api/ocr/unsupported-exts' },

  // ── Quality ──
  get_quality_summary: { method: 'GET', path: '/api/quality/summary' },
  quality_audit: { method: 'GET', path: '/api/quality/audit', paramMap: { maxScore: 'max_score' } },
  re_extract_file: (a) => ({
    method: 'POST', path: '/api/quality/re-extract-file',
    body: { file_id: a.fileId, engine: a.engine },
  }),
  re_extract_low_quality: (a) => ({
    method: 'POST', path: '/api/quality/re-extract-low-quality',
    body: { limit: a.limit },
  }),
  backfill_quality: { method: 'POST', path: '/api/quality/backfill' },

  // ── Model installers ──
  check_bge_installed: { method: 'GET', path: '/api/ai/install/bge/status' },
  install_bge: (a) => ({ method: 'POST', path: '/api/ai/install/bge', body: a }),

  // ── Lark (飞书集成) ──
  get_lark_config: { method: 'GET', path: '/api/integrations/lark' },
  set_lark_config: (a) => ({ method: 'PUT', path: '/api/integrations/lark', body: a.lark }),
  get_lark_status: { method: 'GET', path: '/api/integrations/lark/status' },
  lark_restart: { method: 'POST', path: '/api/integrations/lark/restart' },
  lark_pairing_start: (a) => ({
    method: 'POST', path: '/api/integrations/lark/pairing/start',
    body: { minutes: a.minutes ?? null },
  }),
  lark_pairing_cancel: { method: 'POST', path: '/api/integrations/lark/pairing/cancel' },
  // 服务端返回 `{ bindings: [...] }`；Tauri 命令直接返回数组。
  get_lark_bindings: {
    method: 'GET', path: '/api/lark/bindings',
    transform: (data) => (data as Record<string, unknown>)?.bindings ?? [],
  },
  // 接入自检 / 绑定（服务端实现见 `webapi/routes/lark.rs`）
  lark_self_check: { method: 'GET', path: '/api/integrations/lark/self-check' },
  // 服务端按 `BindRequest` 反序列化（直接吃 req 本体，不是包一层）
  lark_bind_start: (a) => ({ method: 'POST', path: '/api/integrations/lark/bind/start', body: a.req }),
  lark_bind_status: { method: 'GET', path: '/api/integrations/lark/bind/status' },
  // 服务端返回 `{ ok, cancelled }`；Tauri 命令直接返回 bool。
  lark_bind_cancel: {
    method: 'POST', path: '/api/integrations/lark/bind/cancel',
    transform: (data) => !!(data as Record<string, unknown>)?.cancelled,
  },
  lark_bind_dismiss: { method: 'POST', path: '/api/integrations/lark/bind/dismiss' },
};

/** 会话被他人占用时的 403 响应体（session_guard 返回）。 */
export interface SessionDeniedDetail {
  error?: string;
  /** 当前持有会话的 IP */
  session_ip?: string;
  /** 对方空闲超时的剩余秒数，过后本端可登入 */
  expires_in?: number;
}

function dispatchSessionDenied(body: Record<string, unknown>): void {
  if (typeof window !== 'undefined') {
    window.dispatchEvent(new CustomEvent('session-denied', { detail: body }));
  }
}

/**
 * 慢调用阈值：超过它就把「哪条命令、耗了多久」写进 app.log。
 *
 * 2026-10-29 排查界面卡死时**完全没有命令级线索**（后端全活、UI 线程被某个同步命令
 * 堵住，日志里却什么都没有）。同步命令的耗时直接等于 UI 冻结时长，所以这个计时器
 * 是唯一能从日志反推"是谁卡住"的手段。
 */
const SLOW_INVOKE_MS = 2000;

async function reportSlowInvoke(command: string, ms: number): Promise<void> {
  console.warn(`[SLOW-IPC] ${command} took ${ms}ms`);
  if (!isTauri()) return;
  try {
    // 直接用原生 invoke：走本文件的 `invoke` 会形成递归。
    const { invoke: rawInvoke } = await import('@tauri-apps/api/core');
    await rawInvoke('log_slow_invoke', { cmd: command, ms });
  } catch {
    /* 上报失败不影响调用方 */
  }
}

export async function invoke<T = unknown>(command: string, args?: InvokeArgs): Promise<T> {
  const started = Date.now();
  try {
    return await invokeInner<T>(command, args);
  } finally {
    const ms = Date.now() - started;
    if (ms >= SLOW_INVOKE_MS) void reportSlowInvoke(command, ms);
  }
}

async function invokeInner<T = unknown>(command: string, args?: InvokeArgs): Promise<T> {
  if (isTauri()) {
    const { invoke: tauriInvoke } = await import('@tauri-apps/api/core');
    return tauriInvoke<T>(command, args || {});
  }

  const entry = MAPPINGS[command];
  if (!entry) {
    // 曾经这里静默 `return []`，把「Web 端未实现/映射缺失」伪装成「空数据」：
    // 页面不报错、只是空白（依赖中心整块消失就是被这个坑到，见 CHANGELOG
    // 2026-10-09）。改为显式抛错，让调用方/UI 暴露缺失的映射。
    const msg = `[client] No HTTP mapping for "${command}" (web mode)`;
    console.error(msg);
    throw new Error(msg);
  }

  const spec = typeof entry === 'function' ? entry(args || {}) : entry;
  const hasBody = spec.body !== undefined && spec.body !== null;
  // mapping 里显式声明的 query 优先（带 body / 非 GET-DELETE 时也要能传参）。
  const qs = spec.query
    ? buildExplicitQuery(spec.query)
    : !hasBody && (spec.method === 'GET' || spec.method === 'DELETE')
      ? buildQuery(args || {}, spec.paramMap)
      : '';
  const url = getApiBase() + spec.path + qs;

  const headers: Record<string, string> = { Authorization: `Bearer ${getToken()}` };
  if (hasBody) headers['Content-Type'] = 'application/json';

  const resp = await fetch(url, {
    method: spec.method,
    headers,
    body: hasBody ? JSON.stringify(spec.body) : undefined,
  });

  if (resp.status === 401) {
    if (typeof window !== 'undefined') {
      localStorage.removeItem('ls_token')
      window.dispatchEvent(new Event('auth-failed'))
    }
    throw new Error('Token 无效，请重新输入')
  }
  if (resp.status === 403) {
    // 单用户会话：token 正确但本 IP 不是当前会话持有者（或会话被接管）。
    // 不清除本地 token——等对方退出/超时后原 token 依然可用。
    const body = await resp.json().catch(() => ({}) as Record<string, unknown>);
    dispatchSessionDenied(body);
    throw new Error((body.error as string) || '会话被占用');
  }
  if (!resp.ok) {
    const err = await resp.json().catch(() => ({ error: `HTTP ${resp.status}` }));
    throw new Error(err.error || `HTTP ${resp.status}`);
  }

  if (spec.sse) {
    // Work was detached server-side before this response; progress arrives via
    // listen() on /api/events. Close the per-request SSE stream immediately.
    await resp.body?.cancel();
    return undefined as T;
  }

  const data = await resp.json();
  return (spec.transform ? spec.transform(data, args || {}) : data) as T;
}

export async function listen<T = unknown>(
  event: string,
  handler: (payload: T) => void,
  _sessionId?: string,
): Promise<() => void> {
  if (isTauri()) {
    const { listen: tauriListen } = await import('@tauri-apps/api/event');
    return tauriListen<T>(event, (e) => handler(e.payload));
  }

  // Web mode: consume the /api/events SSE bridge via fetch (EventSource cannot
  // send the Authorization header).
  const controller = new AbortController();
  const token = getToken();

  fetch(getApiBase() + '/api/events', {
    headers: { Authorization: `Bearer ${token}` },
    signal: controller.signal,
  }).then(async (resp) => {
    if (resp.status === 401) {
      if (typeof window !== 'undefined') {
        localStorage.removeItem('ls_token');
        window.dispatchEvent(new Event('auth-failed'));
      }
      return;
    }
    if (resp.status === 403) {
      // 会话被他人持有：SSE 是长连接，403 必须显式上报，否则界面毫无反应。
      const body = await resp.json().catch(() => ({}) as Record<string, unknown>);
      dispatchSessionDenied(body);
      return;
    }
    const reader = resp.body!.getReader();
    const decoder = new TextDecoder();
    let buffer = '';

    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      buffer += decoder.decode(value, { stream: true });

      let idx;
      while ((idx = buffer.indexOf('\n\n')) >= 0) {
        const chunk = buffer.slice(0, idx);
        buffer = buffer.slice(idx + 2);

        let eventName = '', data = '';
        for (const line of chunk.split('\n')) {
          if (line.startsWith('event: ')) eventName = line.slice(7);
          if (line.startsWith('data: ')) data += (data ? '\n' : '') + line.slice(6);
        }

        if (eventName === event && data) {
          try {
            handler(JSON.parse(data));
          } catch {
            handler(data as unknown as T);
          }
        }
      }
    }
  }).catch((e: unknown) => {
    // AbortError = 组件卸载时主动中断，属正常路径；其它错误（断网 / 401 / 500）
    // 此前被完全吞掉 —— 表现为"聊天停在思考中、进度不动"，且无任何线索。
    if (e instanceof DOMException && e.name === 'AbortError') return;
    if (e instanceof Error && e.name === 'AbortError') return;
    console.warn('[events] SSE bridge error:', e);
  });

  return () => controller.abort();
}
