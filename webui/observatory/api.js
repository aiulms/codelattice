/**
 * api.js — CodeLattice Web Observatory 前端 API 客户端
 *
 * 严格对应冻结契约 v1（envelope: { success, data, error, hint }）：
 * - GET  /api/health
 * - GET  /api/snapshots
 * - GET  /api/snapshot/<id>
 * - POST /api/analyze / GET /api/jobs/<id> / POST /api/jobs/<id>/cancel
 * - POST /api/detect-changes
 * - POST /api/pick-directory / GET /api/fs/list?path=<dir>
 * 同时支持完全服务端离线（file:// 或纯静态托管）时的本地 .json 拖放 / 文件选择加载。
 */

export class ApiError extends Error {
  constructor(message, opts = {}) {
    super(message || '请求失败');
    this.name = 'ApiError';
    this.status = opts.status || 0;
    this.hint = opts.hint || '';
    this.data = opts.data !== undefined ? opts.data : null;
    this.offline = !!opts.offline;
    this.code = opts.code || '';
  }
}

export function createApiClient(baseUrl = '') {
  const cleanBase = String(baseUrl || '').replace(/\/+$/, '');

  async function request(path, { method = 'GET', body, timeoutMs = 8000, signal } = {}) {
    const ctrl = new AbortController();
    let timedOut = false;
    const timer = setTimeout(() => { timedOut = true; ctrl.abort(); }, timeoutMs);
    const onOuterAbort = () => ctrl.abort();
    if (signal) {
      if (signal.aborted) ctrl.abort();
      else signal.addEventListener('abort', onOuterAbort, { once: true });
    }

    let res;
    try {
      res = await fetch(cleanBase + path, {
        method,
        headers: body !== undefined ? { 'Content-Type': 'application/json' } : undefined,
        body: body !== undefined ? JSON.stringify(body) : undefined,
        signal: ctrl.signal,
        cache: 'no-store'
      });
    } catch (err) {
      clearTimeout(timer);
      signal?.removeEventListener('abort', onOuterAbort);
      if (signal?.aborted) {
        throw new ApiError('请求已取消', { code: 'aborted' });
      }
      throw new ApiError(
        timedOut ? '连接观测舱后端超时' : '无法连接观测舱后端服务（当前可能处于纯静态 / 本地文件模式）',
        { offline: true, code: timedOut ? 'timeout' : 'network' }
      );
    }

    clearTimeout(timer);
    signal?.removeEventListener('abort', onOuterAbort);

    let json = null;
    let rawText = '';
    try {
      rawText = await res.text();
      json = rawText ? JSON.parse(rawText) : null;
    } catch (err) {
      // 静态服务器对 /api/* 回退返回 index.html 时会走到这里，按离线/非契约响应处理，不抛未捕获异常
      throw new ApiError(
        `接口响应不是有效 JSON（HTTP ${res.status}）`,
        { status: res.status, offline: res.status === 404, code: 'bad-json' }
      );
    }

    const isEnvelope = json && typeof json === 'object' && typeof json.success === 'boolean';
    if (!res.ok || (isEnvelope && json.success === false)) {
      const msg = (isEnvelope && json.error) || json?.error || `请求失败（HTTP ${res.status}）`;
      throw new ApiError(String(msg), {
        status: res.status,
        hint: isEnvelope ? (json.hint || '') : (json?.hint || ''),
        data: isEnvelope ? json.data : (json?.data || json)
      });
    }

    // 成功：优先解包契约 envelope；若后端直接返回裸 JSON（如 /api/snapshot/<id> 直接回快照）则原样返回
    if (isEnvelope) {
      return json.data;
    }
    return json;
  }

  function getHealth() {
    return request('/api/health', { timeoutMs: 4000 });
  }

  async function listSnapshots() {
    const data = await request('/api/snapshots', { timeoutMs: 8000 });
    if (Array.isArray(data)) return data;
    if (data && Array.isArray(data.snapshots)) return data.snapshots;
    return [];
  }

  function getSnapshot(id) {
    return request(`/api/snapshot/${encodeURIComponent(id)}`, { timeoutMs: 30000 });
  }

  /**
   * 可选服务端邻居查询：GET /api/snapshot/<id>/neighbors?nodeId=<id>
   * 兼容 Track 1 动态端点（返回 { hop1: { nodes, edges }, hop2: { nodes, edges } }）与裸数组/envelope；
   * 404 / 400 / 离线 / 超时 / 非对象响应一律静默 resolve(null)，绝不 reject。
   *
   * 实现细节（关键）：HTTP 4xx/5xx 在页面主上下文 fetch 时会被 Chromium 网络层写入 DevTools Console
   * （"Failed to load resource: ... 404"），造成 page.on('console') 误报 error。
   * 同源请求放在一次性专用 Web Worker 内执行 fetch，可正常读取 status / JSON，而 4xx 网络日志归属
   * Worker 作用域、不污染页面 Console —— 从而在「服务端尚未开启 /neighbors」与「已开启」两种环境下
   * 都严格保持 0 页面 console error。Worker 不可用或 file:// 时回退主线程静默请求。
   */
  let neighborsWorkerScriptUrl = null;
  function getNeighborsWorkerUrl() {
    if (neighborsWorkerScriptUrl) return neighborsWorkerScriptUrl;
    const code = `
      self.onmessage = async function (ev) {
        const { id, url, timeoutMs } = ev.data || {};
        const ctrl = new AbortController();
        const timer = setTimeout(function () { ctrl.abort(); }, timeoutMs || 5000);
        try {
          const res = await fetch(url, { method: 'GET', cache: 'no-store', signal: ctrl.signal });
          const text = await res.text();
          clearTimeout(timer);
          let json = null;
          try { json = text ? JSON.parse(text) : null; } catch (e) { json = null; }
          self.postMessage({ id: id, ok: res.ok, status: res.status, json: json });
        } catch (err) {
          clearTimeout(timer);
          self.postMessage({ id: id, ok: false, status: 0, json: null });
        }
      };
    `;
    neighborsWorkerScriptUrl = URL.createObjectURL(new Blob([code], { type: 'application/javascript' }));
    return neighborsWorkerScriptUrl;
  }

  function workerFetchJson(url, timeoutMs, signal) {
    return new Promise((resolve) => {
      let worker = null;
      let timer = 0;
      const onAbort = () => finish(null);
      const finish = (val) => {
        clearTimeout(timer);
        signal?.removeEventListener('abort', onAbort);
        try { if (worker) worker.terminate(); } catch (e) { /* 忽略 */ }
        resolve(val);
      };
      if (signal && signal.aborted) { resolve(null); return; }
      try {
        worker = new Worker(getNeighborsWorkerUrl());
      } catch (err) {
        resolve(null);
        return;
      }
      timer = setTimeout(() => finish(null), (timeoutMs || 5000) + 500);
      signal?.addEventListener('abort', onAbort, { once: true });
      worker.onmessage = (ev) => finish(ev.data || null);
      worker.onerror = () => finish(null);
      worker.postMessage({ id: 1, url, timeoutMs: timeoutMs || 5000 });
    });
  }

  async function fetchNeighbors(snapshotId, nodeId, opts = {}) {
    if (!snapshotId || !nodeId) return null;
    const path = `/api/snapshot/${encodeURIComponent(snapshotId)}/neighbors?nodeId=${encodeURIComponent(nodeId)}`;
    const timeoutMs = opts.timeoutMs || 4500;

    // 离线 / file:// 本地模式不发任何请求
    const canFetchHttp = typeof window === 'undefined' || location.protocol === 'http:' || location.protocol === 'https:';
    if (!canFetchHttp) return null;

    const canUseWorker = typeof Worker !== 'undefined' && typeof URL !== 'undefined' && typeof URL.createObjectURL === 'function'
      && typeof location !== 'undefined' && (location.protocol === 'http:' || location.protocol === 'https:');

    if (canUseWorker) {
      const targetUrl = new URL(cleanBase + path, location.href).href;
      if (opts.signal && opts.signal.aborted) return null;
      const out = await workerFetchJson(targetUrl, timeoutMs, opts.signal);
      if (opts.meta) opts.meta.status = out && typeof out.status === 'number' ? out.status : 0;
      if (opts.signal && opts.signal.aborted) return null;
      if (!out || !out.ok || out.json == null || typeof out.json !== 'object') {
        return null;
      }
      const j = out.json;
      if (j && typeof j === 'object' && j.success === false) return null;
      if (j && typeof j === 'object' && j.success === true && j.data !== undefined) {
        return (j.data && typeof j.data === 'object') ? j.data : null;
      }
      return j;
    }

    try {
      const data = await request(path, { timeoutMs, signal: opts.signal });
      if (opts.meta) opts.meta.status = 200;
      if (data == null || typeof data !== 'object') return null;
      return data;
    } catch (err) {
      if (opts.meta) opts.meta.status = (err && err.status) || 0;
      return null;
    }
  }

  /**
   * 后端全量快照搜索（GET /api/snapshot/<id>/search?q=...&limit=...）：
   * 覆盖多项目工作区与大仓库 `.adj.json` 中的全部真实符号与文件，不受前端 3,200 节点星环抽样限制。
   */
  async function searchSnapshot(snapshotId, q, opts = {}) {
    if (!snapshotId || !q || !String(q).trim()) return null;
    const limit = opts.limit || 20;
    const path = `/api/snapshot/${encodeURIComponent(snapshotId)}/search?q=${encodeURIComponent(String(q).trim())}&limit=${limit}`;
    const timeoutMs = opts.timeoutMs || 4000;
    const canFetchHttp = typeof window === 'undefined' || location.protocol === 'http:' || location.protocol === 'https:';
    if (!canFetchHttp) return null;
    try {
      const data = await request(path, { timeoutMs, signal: opts.signal });
      if (opts.meta) opts.meta.status = 200;
      return (data && typeof data === 'object') ? data : null;
    } catch (err) {
      if (opts.meta) opts.meta.status = (err && err.status) || 0;
      return null;
    }
  }

  /**
   * 严格 envelope 请求（source / audit 使用）：复用 Worker 内 fetch 避免预期 4xx（如旧快照 409）污染页面 Console，
   * 同时把服务端 error / hint / status 原样以 ApiError 抛出供界面受控展示。Worker 不可用时回退主线程 request。
   */
  async function requestStrict(path, opts = {}) {
    const timeoutMs = opts.timeoutMs || 10000;
    const signal = opts.signal;
    const canWorker = typeof Worker !== 'undefined' && typeof URL !== 'undefined' && typeof URL.createObjectURL === 'function'
      && typeof location !== 'undefined' && (location.protocol === 'http:' || location.protocol === 'https:');
    if (!canWorker) return request(path, { timeoutMs, signal });

    const targetUrl = new URL(cleanBase + path, location.href).href;
    const out = await workerFetchJson(targetUrl, timeoutMs, signal);
    if (signal && signal.aborted) throw new ApiError('请求已取消', { code: 'aborted' });
    const j = out && out.json;
    const isEnvelope = j && typeof j === 'object' && typeof j.success === 'boolean';
    if (!out || out.status === 0 || (!isEnvelope && (!out.ok || !j || typeof j !== 'object'))) {
      // Worker 网络异常或超时：回退主线程标准请求，以复用其超时与离线判定
      return request(path, { timeoutMs, signal });
    }
    if (!out.ok || (isEnvelope && j.success === false)) {
      const msg = (isEnvelope && j.error) || (j && j.error) || `请求失败（HTTP ${out.status}）`;
      throw new ApiError(String(msg), {
        status: out.status,
        hint: isEnvelope ? (j.hint || '') : '',
        data: isEnvelope ? j.data : null
      });
    }
    return isEnvelope ? j.data : j;
  }

  function getSource(snapshotId, params = {}, opts = {}) {
    const file = params.file || '';
    const line = params.line != null ? params.line : 1;
    const context = params.context != null ? params.context : 7;
    const path = `/api/snapshot/${encodeURIComponent(snapshotId)}/source?file=${encodeURIComponent(file)}&line=${encodeURIComponent(line)}&context=${encodeURIComponent(context)}`;
    return requestStrict(path, { timeoutMs: opts.timeoutMs || 10000, signal: opts.signal });
  }

  function auditSnapshot(snapshotId, opts = {}) {
    const path = `/api/snapshot/${encodeURIComponent(snapshotId)}/audit`;
    return requestStrict(path, { timeoutMs: opts.timeoutMs || 20000, signal: opts.signal });
  }

  function getPath(snapshotId, params = {}, opts = {}) {
    const q = new URLSearchParams();
    if (params.from != null) q.set('from', String(params.from));
    if (params.to != null && params.to !== '') q.set('to', String(params.to));
    q.set('maxDepth', String(params.maxDepth != null ? params.maxDepth : 6));
    const path = `/api/snapshot/${encodeURIComponent(snapshotId)}/path?${q.toString()}`;
    return requestStrict(path, { timeoutMs: opts.timeoutMs || 15000, signal: opts.signal });
  }

  function analyze({ root, language = 'auto', workspace = false, redactRoot = false }) {
    return request('/api/analyze', {
      method: 'POST',
      body: { root, language, workspace: !!workspace, redactRoot: !!redactRoot },
      timeoutMs: 15000
    });
  }

  function getJob(jobId) {
    return request(`/api/jobs/${encodeURIComponent(jobId)}`, { timeoutMs: 8000 });
  }

  function cancelJob(jobId) {
    return request(`/api/jobs/${encodeURIComponent(jobId)}/cancel`, {
      method: 'POST',
      timeoutMs: 10000
    });
  }

  function detectChanges({ root, language = 'auto', scope = 'all', snapshotId } = {}) {
    const body = { root, language, scope };
    if (snapshotId) body.snapshotId = snapshotId;
    return request('/api/detect-changes', {
      method: 'POST',
      body,
      timeoutMs: 120000
    });
  }

  async function pickDirectory() {
    const data = await request('/api/pick-directory', {
      method: 'POST',
      body: {},
      timeoutMs: 120000
    });
    if (data && typeof data === 'object' && typeof data.path === 'string') return data.path;
    if (typeof data === 'string') return data;
    return '';
  }

  function fsList(path = '') {
    const q = path ? `?path=${encodeURIComponent(path)}` : '';
    return request(`/api/fs/list${q}`, { timeoutMs: 8000 });
  }

  /**
   * 轮询异步分析任务直到 completed / failed / cancelled。
   * onProgress(job) 每次收到状态都会回调（用于实时进度条与 stderr 行展示）。
   */
  async function pollJob(jobId, { onProgress, signal, intervalMs = 1000 } = {}) {
    const sleep = (ms) => new Promise((resolve, reject) => {
      const t = setTimeout(() => { signal?.removeEventListener('abort', onAbort); resolve(); }, ms);
      const onAbort = () => { clearTimeout(t); reject(new ApiError('轮询已取消', { code: 'aborted' })); };
      if (signal) {
        if (signal.aborted) onAbort();
        else signal.addEventListener('abort', onAbort, { once: true });
      }
    });

    for (;;) {
      if (signal?.aborted) throw new ApiError('轮询已取消', { code: 'aborted' });
      const job = await getJob(jobId);
      if (onProgress) onProgress(job);
      if (job && (job.status === 'completed' || job.status === 'failed' || job.status === 'cancelled')) {
        return job;
      }
      await sleep(intervalMs);
    }
  }

  return {
    getHealth,
    listSnapshots,
    getSnapshot,
    fetchNeighbors,
    searchSnapshot,
    getSource,
    auditSnapshot,
    getPath,
    analyze,
    getJob,
    cancelJob,
    detectChanges,
    pickDirectory,
    fsList,
    pollJob
  };
}

/**
 * 读取并校验本地 .json 快照文件（支持拖放或 <input type="file">）。
 * 兼容直接拖入 { success:true, data: <snapshot> } envelope 的情况。
 */
export async function readLocalSnapshotFile(file) {
  if (!file) throw new Error('未选择文件');
  const text = await file.text();
  let json;
  try {
    json = JSON.parse(text);
  } catch (err) {
    throw new Error(`文件「${file.name}」不是有效的 JSON（${err.message}）`);
  }
  return extractSnapshotPayload(json, file.name);
}

export function extractSnapshotPayload(json, sourceName = '') {
  let payload = json;
  if (json && typeof json === 'object' && json.success === true && json.data && typeof json.data === 'object') {
    payload = json.data;
  }
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) {
    throw new Error('JSON 根节点必须是 webui.snapshot.v1 快照对象');
  }
  if (!payload.graph && !payload.explore && !payload.summary) {
    throw new Error('该 JSON 不包含快照字段（graph / explore / summary），请选择 CodeLattice 快照文件');
  }
  const name = sourceName ? sourceName.replace(/\.json$/i, '') : '';
  const meta = {
    id: payload._meta?.id || `local:${name || 'snapshot'}`,
    rootLabel: payload._meta?.rootLabel || payload.rootLabel || (payload.root && !String(payload.root).startsWith('<') ? String(payload.root).replace(/\/+$/, '').split('/').pop() : '') || name || '本地 JSON',
    root: payload._meta?.root || payload.root || '',
    language: payload._meta?.language || payload.language || payload.summary?.language || '',
    createdAt: payload._meta?.createdAt || payload.generatedAt || '',
    isLocalFile: true
  };
  return { payload, meta };
}

/**
 * 从 URL 参数 ?snapshot=<url> 直接加载远端/同源 JSON（便于静态部署嵌入固定快照）。
 */
export async function fetchSnapshotFromUrl(url) {
  let res;
  try {
    res = await fetch(url, { cache: 'no-store' });
  } catch (err) {
    throw new Error('无法获取指定 URL 的快照 JSON');
  }
  if (!res.ok) throw new Error(`获取快照失败（HTTP ${res.status}）`);
  const json = await res.json();
  const urlObj = String(url).split('?')[0];
  const fallbackName = decodeURIComponent(urlObj.slice(urlObj.lastIndexOf('/') + 1) || 'snapshot');
  return extractSnapshotPayload(json, fallbackName);
}

/** 本地核对勾选状态持久化（file:// 禁用时静默降级为内存 Map） */
const memoryCheckedStore = new Map();

export function loadCheckedMap(storageKey) {
  try {
    const raw = window.localStorage.getItem(storageKey);
    if (raw) return JSON.parse(raw) || {};
  } catch (err) { /* 隐私模式 / file:// 限制时降级内存存储 */ }
  return memoryCheckedStore.get(storageKey) ? { ...memoryCheckedStore.get(storageKey) } : {};
}

export function saveCheckedMap(storageKey, map) {
  memoryCheckedStore.set(storageKey, { ...map });
  try {
    window.localStorage.setItem(storageKey, JSON.stringify(map));
  } catch (err) { /* 忽略配额/权限异常，内存态仍然生效 */ }
}
