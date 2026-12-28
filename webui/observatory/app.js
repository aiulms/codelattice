/**
 * app.js — CodeLattice Web Observatory 主状态控制器
 *
 * 职责：
 * - 顶栏项目/快照浮层（原生选目录、目录浏览回退、异步分析进度与取消、快照库切换、本地 JSON 文件与拖拽）；
 * - 全景星环 / 调用流向双视图协调（Tab 切换、重置视角、缓转开关、焦点星与 HUD 联动）；
 * - 真实 detect-changes（查本地改动）接入：变更符号置顶切换器（Git 改动徽标）、真实 risk / changedFiles / reviewChecklist；
 * - 全量真实符号/文件搜索（/ 聚焦、上下键、回车）；热点/变更快速切换（‹ › 与数字键 1–5）；
 * - 右侧 Linear 风面板：4 个真实指标、3 条聚光过滤条、渐进展开清单（原因 + 星环光束脉冲 + 本地 ✓ 核对持久化）；
 * - 干净的离线、空态与错误提示；任何网络/解析失败均受控降级，不抛出未捕获异常。
 */

import { createApiClient, ApiError, readLocalSnapshotFile, extractSnapshotPayload, fetchSnapshotFromUrl, loadCheckedMap, saveCheckedMap } from './api.js';
import { buildSnapshotModel, buildStarPlan, getSymbolAnalysis, applyDetectChanges, computeOneLiner, escapeHtml, shortFileWithLine, mergeRemoteHop2, ensureRemoteNodeRegistered, hydrateRemoteHop1, stableCheckKey, isTestPath, classifyRelation } from './snapshot-adapter.js';
import { TorusCanvas } from './torus-canvas.js';
import { FlowView } from './flow-view.js';

const $ = (id) => document.getElementById(id);
const api = createApiClient('');
const DEFAULT_SEARCH_PLACEHOLDER = '搜索符号…';

const DEFAULT_LANGS = ['auto', 'rust', 'cangjie', 'typescript', 'javascript', 'arkts', 'c', 'cpp', 'python', 'shell', 'objc'];
const CAT_NAMES = {
  all: '',
  confirmed: '高置信调用（纯白实线）',
  candidate: '低置信待核对（琥珀虚线，勾选后转翠绿）',
  boundary: '跨模块 / 测试 / FFI 边界（青/红实线）'
};

const state = {
  ready: false,
  serverOnline: false,
  health: null,
  snapshots: [],
  currentSnapshotId: '',
  model: null,
  detectChanges: null,
  dcRunning: false,
  analysis: null,
  view: 0,
  filter: 'all',
  activeTab: 'review',
  expandedRow: null,
  checkedMap: {},
  checkedStorageKey: '',
  quickList: [],
  quickIndex: 0,
  sectorTopTarget: [],
  workspaceMode: false,
  analysisJob: null,
  jobPollController: null,
  fsPath: '',
  searchMatches: [],
  searchSel: 0,
  searchAbort: null,
  searchTimer: 0,
  searchReqSeq: 0,
  searchRemoteTotal: 0,
  loaded: false,
  drawerOpen: false,
  flyIn: null,
  neighborsCache: new Map(),
  neighborsDisabled: false,
  neighborsAbort: null,
  neighborsReqSeq: 0,
  drawerMode: 'symbol',
  auditResult: null,
  auditLoading: false,
  auditError: '',
  auditSeq: 0,
  auditAbort: null,
  spotlight: null,
  focalSourceOpen: false,
  pathFromId: null,
  pathChain: null,
  pathSeq: 0,
  pathAbort: null,
  dcSeq: 0
};

/* ==================== 通用提示 ==================== */
let toastTimer = 0;
function showToast(msg, kind = '') {
  const el = $('toast');
  el.textContent = String(msg || '');
  el.className = kind ? kind : '';
  const sr = $('stage').getBoundingClientRect();
  const halfW = Math.min(el.offsetWidth || 260, sr.width - 32) / 2;
  el.style.left = Math.round(sr.left + sr.width / 2 - halfW) + 'px';
  el.classList.add('show');
  clearTimeout(toastTimer);
  toastTimer = setTimeout(() => el.classList.remove('show'), 3000);
}

function shortPathForHud(file, line) {
  if (!file) return '外部 / 标准库符号';
  return line ? `${file}:${line}` : file;
}

function fmtTime(ts) {
  if (!ts) return '';
  const d = new Date(ts);
  if (isNaN(d.getTime())) return String(ts).slice(0, 16);
  const p = (n) => String(n).padStart(2, '0');
  return `${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`;
}

/* ==================== 浮动抽屉 / 飞入缩放 / 单源焦点胶囊状态协调 ==================== */
function updateDrawerToggleBadge() {
  const m = state.analysis ? state.analysis.metrics : null;
  const review = m ? m.review : 0;
  $('drawerPendingCount').textContent = review > 99 ? '99+' : String(review);
  $('drawerPendingCount').style.display = review > 0 ? 'inline-block' : 'none';
  $('drawerPendingDot').style.display = review > 0 ? 'block' : 'none';
}

function updateTacticalVisibility() {
  const tc = $('tacticalCard');
  const show = state.view === 0 && !!state.analysis && !state.drawerOpen;
  tc.style.display = state.analysis ? 'block' : 'none';
  tc.classList.toggle('is-hidden', !show);
  tc.setAttribute('aria-hidden', show ? 'false' : 'true');
}

function setDrawerOpen(open, opts = {}) {
  const next = !!open;
  state.drawerOpen = next;
  const panel = $('sidePanel');
  panel.classList.toggle('open', next);
  panel.setAttribute('aria-hidden', next ? 'false' : 'true');
  document.body.classList.toggle('drawer-open', next);
  const btn = $('btnToggleDrawer');
  btn.classList.toggle('active', next);
  btn.setAttribute('aria-expanded', next ? 'true' : 'false');
  torus.setDrawerOpen(next);
  if (!next) {
    state.expandedRow = null;
    document.querySelectorAll('.crow.expanded').forEach(r => r.classList.remove('expanded'));
  }
  updateTacticalVisibility();
  if (next && !opts.silent && state.analysis) {
    renderRightPanel();
    renderTabsAndList();
  }
  syncDrawerModeUi();
}

function syncDrawerModeUi() {
  const isAudit = state.drawerMode === 'audit' && !!state.model;
  const isImpact = state.drawerMode === 'impact' && !!(state.detectChanges && state.detectChanges.impact);
  if (state.drawerMode === 'impact' && !isImpact) state.drawerMode = 'symbol';
  const panel = $('sidePanel');
  panel.classList.toggle('audit-mode', isAudit);
  panel.classList.toggle('impact-mode', isImpact);
  const headTitle = panel.querySelector('.sp-head-title');
  if (headTitle) headTitle.textContent = isAudit ? '架构体检' : (isImpact ? '提交前冲击波' : '符号详情');
  const auditNav = $('btnViewAudit');
  if (auditNav) {
    const activeAudit = isAudit && state.drawerOpen;
    auditNav.classList.toggle('active', activeAudit);
    auditNav.setAttribute('aria-pressed', activeAudit ? 'true' : 'false');
  }
  $('auditPanel').style.display = isAudit ? 'flex' : 'none';
  $('impactPanel').style.display = isImpact ? 'block' : 'none';
  if (isAudit) renderAuditPanel();
  if (isImpact) renderImpactPanel();
}

function syncFlyInPill(info) {
  const pill = $('flyinPill');
  if (info && info.active) {
    state.flyIn = { label: info.label || '', sectorIndex: info.sectorIndex, nodeId: info.nodeId || null };
    // 飞入镜头开启时收起瞬时 toast，保持沉浸画面干净
    $('toast').classList.remove('show');
    clearTimeout(toastTimer);
    if (state.view === 0) {
      $('flyinPillText').textContent = `聚焦区域：${info.label || '局部模块'} · 按 Esc 返回全景`;
      pill.style.display = 'flex';
    }
  } else {
    state.flyIn = null;
    pill.style.display = 'none';
  }
}

function exitFlyIn() {
  const exited = torus.exitFlyIn(false);
  state.flyIn = null;
  $('flyinPill').style.display = 'none';
  return exited;
}

/* ==================== 初始化子组件 ==================== */
const torus = new TorusCanvas({
  canvas: $('torusCanvas'),
  stage: $('stage'),
  roadsignLayer: $('roadsignLayer'),
  canvasTip: $('canvasTip'),
  tacticalCard: $('tacticalCard'),
  torusControls: $('torusControls'),
  legendBar: $('legendBar'),
  flyinPill: $('flyinPill'),
  onSelectNode: (nodeId, info = {}) => {
    if (!state.model) return;
    const node = state.model.nodesById.get(nodeId);
    if (!node && !(state.analysis && state.analysis.focal.id === nodeId)) return;
    if (info.flyIn) {
      // 双击飞入：仅同步符号数据与射线，镜头由随后的 flyInToStar 接管
      focusTarget(nodeId, { animateCamera: false });
      return;
    }
    if (torus.isFlyIn()) exitFlyIn();
    focusTarget(nodeId, { animateCamera: true });
    setDrawerOpen(true); // 单击任意星点平滑滑出详情抽屉
  },
  onSelectSector: (s) => {
    const targetId = state.sectorTopTarget[s];
    const sec = state.model?.sectors[s];
    if (targetId) {
      focusTarget(targetId, { silentToast: true });
      showToast(`已转到模块「${sec ? sec.label : ''}」并聚焦 ${state.analysis ? state.analysis.focal.name : ''}`);
    } else if (sec) {
      showToast(`已转到模块「${sec.label}」`);
    }
  },
  onFlyIn: (info) => {
    syncFlyInPill(info);
  }
});

const flow = new FlowView({
  flowView: $('flowView'),
  flowStage: $('flowStage'),
  flowSvg: $('flowSvg'),
  flowCallers: $('flowCallers'),
  flowHeroCol: $('flowHeroCol'),
  flowRightSecs: $('flowRightSecs'),
  flowLeftTitle: $('flowLeftTitle'),
  flowRightTitle: $('flowRightTitle'),
  btnRetarget: $('btnFlowRetarget'),
  onRetarget: (otherId, name) => {
    focusTarget(otherId);
    if (state.view !== 1) setView(1);
    showToast(`已设为当前焦点：${name}`);
  },
  onShowMore: (tabKey) => {
    state.activeTab = tabKey === 'in' ? 'in' : 'out';
    state.drawerMode = 'symbol';
    renderTabsAndList();
    setDrawerOpen(true, { silent: true });
    const sec = $('sidePanel');
    sec.style.boxShadow = 'inset 2px 0 0 rgba(56,189,248,0.7), 0 24px 60px rgba(0,0,0,0.55)';
    setTimeout(() => { sec.style.boxShadow = ''; }, 700);
    showToast(tabKey === 'in' ? '右侧「上游调用」已列出全部上游项' : '右侧「下游与测试」已列出全部下游项');
  },
  onPathAction: (op) => {
    if (op === 'choose-target') startPathTargetPick();
    else if (op === 'trace-entry') runTraceFromCurrent();
    else if (op === 'clear-path') clearPathChain();
  }
});

torus.start();

/* ==================== 视图切换 ==================== */
function setView(v) {
  state.view = v ? 1 : 0;
  const isTorus = state.view === 0;
  $('btnViewTorus').classList.toggle('active', isTorus);
  $('btnViewFlow').classList.toggle('active', !isTorus);
  $('btnViewTorus').setAttribute('aria-selected', isTorus ? 'true' : 'false');
  $('btnViewFlow').setAttribute('aria-selected', isTorus ? 'false' : 'true');
  $('flowView').classList.toggle('active', !isTorus);

  const hasModel = !!state.model;
  if (!isTorus) {
    if (torus.isFlyIn()) torus.exitFlyIn(true);
    state.flyIn = null;
    $('flyinPill').style.display = 'none';
    torus.hideTip();
  }
  $('torusControls').style.display = isTorus && hasModel ? 'flex' : 'none';
  $('legendBar').style.display = isTorus && hasModel ? 'flex' : 'none';
  $('roadsignLayer').style.display = isTorus && hasModel ? 'block' : 'none';
  updateTacticalVisibility();

  torus.setDrawerOpen(state.drawerOpen);
  torus.setVisible(isTorus && hasModel);
  flow.setActive(!isTorus && hasModel);
}

/* ==================== 快照装载与焦点管理 ==================== */
function loadSnapshotObject(rawSnapshot, extraMeta = {}, opts = {}) {
  let model;
  try {
    // 兼容传入裸快照或 { success:true, data: <snapshot> } envelope
    const extracted = extractSnapshotPayload(rawSnapshot, '');
    const cleanOverride = {};
    for (const [k, v] of Object.entries(extraMeta || {})) {
      if (v !== undefined && v !== null && v !== '') cleanOverride[k] = v;
    }
    model = buildSnapshotModel(extracted.payload, { ...extracted.meta, ...cleanOverride });
  } catch (err) {
    showToast(`快照加载失败：${err.message}`, 'err');
    return false;
  }

  // 停止当前无关任务的轮询视图状态（后台任务继续在服务端跑完）
  state.model = model;
  state.detectChanges = null;
  state.dcRunning = false;
  state.currentSnapshotId = model.meta.id || (extraMeta.id || '');
  state.filter = 'all';
  state.activeTab = 'review';
  state.expandedRow = null;
  state.neighborsCache = new Map();
  state.neighborsDisabled = false;
  state.auditResult = null;
  state.auditLoading = false;
  state.auditError = '';
  state.spotlight = null;
  state.drawerMode = 'symbol';
  state.auditSeq += 1;
  state.pathSeq += 1;
  state.dcSeq += 1;
  state.pathFromId = null;
  state.pathChain = null;
  if (state.pathAbort) { try { state.pathAbort.abort(); } catch (e) {} state.pathAbort = null; }
  $('searchInput').placeholder = DEFAULT_SEARCH_PLACEHOLDER;
  flow.setPicking(false);
  flow.setPath(null);
  if (state.auditAbort) { try { state.auditAbort.abort(); } catch (e) {} state.auditAbort = null; }
  torus.clearSpotlight();
  resetFocalSourceBox();
  syncDrawerModeUi();
  if (state.neighborsAbort) { try { state.neighborsAbort.abort(); } catch (e) {} state.neighborsAbort = null; }
  torus.exitFlyIn(false);
  state.flyIn = null;
  $('flyinPill').style.display = 'none';
  setDrawerOpen(opts.drawerOpen != null ? !!opts.drawerOpen : false, { silent: true });

  state.checkedStorageKey = `cl-obs-checked:${model.meta.id || ''}:${model.meta.root || ''}:${model.meta.createdAt || ''}`;
  state.checkedMap = loadCheckedMap(state.checkedStorageKey);
  state.searchRemoteTotal = 0;

  const starPlan = buildStarPlan(model, null);
  torus.setData(model, starPlan);

  // 预计算每个模块扇区最值得聚焦的真实符号（用于路牌点击）
  state.sectorTopTarget = model.sectors.map(sec => {
    let best = null, bestScore = -1;
    for (const n of model.nodesById.values()) {
      if (n.sectorIndex !== sec.index) continue;
      const score = (n.kind === 'symbol' ? 100000 : 0) + (n.isHotspot || n.hotspotRank >= 0 ? 50000 : 0)
        + (n.entryPoint ? 20000 : 0) + (n.inDegree + n.outDegree) * 10;
      if (score > bestScore) { bestScore = score; best = n; }
    }
    return best ? best.id : null;
  });

  // 顶栏徽标与提示
  $('repoChipLabel').textContent = model.meta.rootLabel || '当前快照';
  $('repoChip').title = `${model.meta.root || model.meta.rootLabel}\n节点 ${model.summary.nodeCount} · 边 ${model.summary.edgeCount} · 符号 ${model.summary.symbolCount}${model.truncated ? '（graph 已截断）' : ''}`;
  const dot = $('repoDot');
  dot.classList.remove('offline');
  dot.classList.toggle('local', !!extraMeta.isLocalFile || !state.serverOnline);
  $('backendBadge').style.display = state.serverOnline ? 'none' : 'inline-block';

  $('btnDetectChanges').classList.remove('has-git');
  $('btnDetectChanges').disabled = false;
  $('btnDetectChanges').textContent = '查本地改动';
  updateDrawerToggleBadge();
  $('gitStrip').style.display = 'none';
  $('gitBox').style.display = 'none';
  $('welcomeState').classList.add('hidden');

  renderSnapshotList();
  buildQuickList();

  const firstFocal = opts.focalId || model.defaultFocalId;
  if (firstFocal) {
    focusTarget(firstFocal, { animateCamera: true, keepFilter: false, silent: true });
  } else {
    state.analysis = null;
    renderRightPanelEmpty('快照中未包含符号节点。');
    setView(0);
  }
  setView(opts.view != null ? opts.view : 0);
  state.loaded = true;
  return true;
}

async function loadSnapshotById(id) {
  const itemMeta = state.snapshots.find(s => s.id === id) || {};
  try {
    const raw = await api.getSnapshot(id);
    const payload = extractSnapshotPayload(raw, id).payload;
    const ok = loadSnapshotObject(payload, {
      id,
      root: itemMeta.root || payload._meta?.root || payload.root,
      rootLabel: itemMeta.rootLabel || payload._meta?.rootLabel,
      language: itemMeta.language || payload.language,
      createdAt: itemMeta.createdAt || payload.createdAt,
      workspaceMode: itemMeta.workspaceMode
    });
    if (ok) {
      state.currentSnapshotId = id;
      renderSnapshotList();
    }
    return ok;
  } catch (err) {
    showToast(`加载快照「${id}」失败：${err.message}`, 'err');
    return false;
  }
}

function focusTarget(targetRef, opts = {}) {
  if (!state.model) return;
  const options = opts || {};
  const analysis = getSymbolAnalysis(state.model, targetRef, state.detectChanges, state.checkedMap);
  if (!analysis) {
    if (!options.silent) showToast('未在快照中找到该符号节点', 'warn');
    return;
  }

  state.analysis = analysis;
  if (!options.keepSpotlight) clearSpotlightState();
  if (!options.keepPath) clearPathStateOnly();
  state.drawerMode = 'symbol';
  resetFocalSourceBox();
  syncDrawerModeUi();
  if (!options.keepFilter) state.filter = 'all';
  if (!options.keepTab) state.activeTab = 'review';
  state.expandedRow = null;

  torus.setFilter(state.filter);
  torus.setFocus({
    focalNode: analysis.focal,
    chords: analysis.chords,
    hop2Chords: analysis.hop2Chords || [],
    boundaryAlert: analysis.boundaryAlert,
    riskLevel: analysis.riskLevel,
    animateCamera: options.animateCamera !== false
  });

  flow.update(analysis);
  flow.setFilter(state.filter);
  renderHud();
  renderRightPanel();
  renderFilterUi();
  renderTabsAndList();
  updateQuickActiveUi();
  updateDrawerToggleBadge();
  updateTacticalVisibility();
  if (options.openDrawer) setDrawerOpen(true, { silent: true });

  // 可选：服务端 /neighbors 邻居增强（Worker 内静默请求，404/离线零 Console 报错，失败自动停用）
  maybeEnrichNeighborsFromServer(analysis);
}

function applyRemoteNeighborsToAnalysis(analysis, remoteData, opts = {}) {
  if (!analysis || !state.model || !remoteData) return 0;
  const skipTorus = !!opts.skipTorus;
  // 先补全 1-hop（解决全仓搜索命中 3,200 主图外符号时原本 0 条本地边的问题）
  const hop1Added = hydrateRemoteHop1(state.model, analysis.focal.id, remoteData);
  let targetAnalysis = analysis;
  if (hop1Added > 0) {
    const refreshed = getSymbolAnalysis(state.model, analysis.focal.id, state.detectChanges, state.checkedMap);
    if (refreshed) {
      refreshed._remoteMerged = true;
      state.analysis = refreshed;
      targetAnalysis = refreshed;
    }
  }
  const hop2Added = mergeRemoteHop2(targetAnalysis, state.model, remoteData, state.detectChanges, state.checkedMap);
  if (hop1Added > 0) {
    if (!skipTorus) {
      torus.setFocus({
        focalNode: targetAnalysis.focal,
        chords: targetAnalysis.chords,
        hop2Chords: targetAnalysis.hop2Chords || [],
        boundaryAlert: targetAnalysis.boundaryAlert,
        riskLevel: targetAnalysis.riskLevel,
        animateCamera: false
      });
    }
    flow.update(targetAnalysis);
    flow.setFilter(state.filter);
    renderHud();
    renderRightPanel();
    renderFilterUi();
    renderTabsAndList();
    updateDrawerToggleBadge();
  } else if (hop2Added > 0) {
    if (!skipTorus) torus.setHop2Chords(targetAnalysis.hop2Chords);
    renderMetricsAndBars();
    renderHud();
  }
  return hop1Added + hop2Added;
}

async function maybeEnrichNeighborsFromServer(analysis) {
  if (!state.model || !state.serverOnline || state.neighborsDisabled) return;
  const sid = state.currentSnapshotId || (state.model.meta && state.model.meta.id);
  if (!sid || String(sid).startsWith('local:')) return;
  const focalId = analysis.focal.id;
  const key = `${sid}|${focalId}`;

  if (state.neighborsCache.has(key)) {
    const cached = state.neighborsCache.get(key);
    if (cached && !analysis._remoteMerged) {
      analysis._remoteMerged = true;
      applyRemoteNeighborsToAnalysis(analysis, cached, { skipTorus: !!state.spotlight });
    }
    return;
  }

  if (state.neighborsAbort) { try { state.neighborsAbort.abort(); } catch (e) {} }
  const ctrl = new AbortController();
  state.neighborsAbort = ctrl;
  const seq = ++state.neighborsReqSeq;
  const meta = {};
  const data = await api.fetchNeighbors(sid, focalId, { signal: ctrl.signal, timeoutMs: 4500, meta });
  // 响应回来时若用户已切到别的焦点或换了快照，只写缓存、不改动当前画面
  const stale = ctrl.signal.aborted || seq !== state.neighborsReqSeq || state.currentSnapshotId !== sid || (state.spotlight && torus.focalNode && torus.focalNode.id !== focalId);
  if (data) {
    if (state.neighborsCache.size > 120) state.neighborsCache.clear();
    state.neighborsCache.set(key, data);
    if (!stale && state.analysis === analysis) {
      analysis._remoteMerged = true;
      applyRemoteNeighborsToAnalysis(analysis, data, { skipTorus: !!state.spotlight });
    }
    return;
  }
  // 404/400/405/离线：服务端不支持该端点，本会话内自动停用远程邻居请求（本地 2-hop 依然完整可用）
  if (meta.status === 404 || meta.status === 400 || meta.status === 405 || meta.status === 0 || meta.status === undefined) {
    if (!stale) state.neighborsDisabled = true;
  }
}

/* ==================== 顶栏 HUD 与右侧面板 ==================== */
function renderHud() {
  const a = state.analysis;
  if (!a) {
    updateTacticalVisibility();
    return;
  }
  const f = a.focal;
  $('tcSym').textContent = f.name;
  $('tcSym').title = `${f.fullLabel || f.name}\n${shortPathForHud(f.file, f.line)}`;

  // 胶囊内不重复展示与统计文本相同的徽标（「高置信」「待核对 N」已由 tcStats 表达）
  const rb = $('tcRisk');
  rb.textContent = a.badge.text;
  rb.className = 'risk-badge ' + a.badge.cls;
  const redundantBadge = a.badge.text === '高置信' || /^待核对 \d+$/.test(a.badge.text);
  rb.style.display = redundantBadge ? 'none' : 'inline-block';

  const m = a.metrics;
  const hop2 = m.hop2Count || 0;
  // 计算爆炸半径（当前焦点 + 1 跳 + 2 跳波及的去重本地模块数），>= 2 个模块直接亮在主舞台 HUD
  const touchedMods = new Set();
  const addMod = (nd) => {
    if (!nd || nd.isExternal) return;
    const mk = nd.sectorLabel || nd.moduleKey || '';
    if (mk && mk !== '外部与标准库') touchedMods.add(mk);
  };
  addMod(f);
  for (const it of (a.allItems || [])) addMod(state.model?.nodesById.get(it.otherId));
  for (const it of (a.hop2Items || [])) addMod(state.model?.nodesById.get(it.otherId));
  const blastMods = touchedMods.size;
  const blastHtml = blastMods >= 2
    ? `<span class="st-sep">·</span><span class="st-blast${blastMods >= 4 ? ' is-high' : ''}">波及 ${blastMods} 模块</span>`
    : '';
  $('tcStats').innerHTML = `<span class="st-sep">·</span><span class="st-ok">${m.confirmed} 高置信</span><span class="st-sep">·</span><span class="${m.review > 0 ? 'st-rev' : 'st-ok'}">${m.review} 待核对</span>${hop2 > 0 ? `<span class="st-sep">·</span><span class="st-hop">2跳波及 ${hop2}</span>` : ''}${blastHtml}`;

  $('tcFile').textContent = shortPathForHud(f.file, f.line);
  $('tcFile').title = shortPathForHud(f.file, f.line);
  $('tacticalCard').style.borderLeftColor = a.riskLevel === 'high' ? 'rgba(255,77,109,0.78)' : (a.riskLevel === 'mid' ? 'rgba(251,191,36,0.72)' : 'rgba(16,185,129,0.72)');
  updateTacticalVisibility();

  $('lgBoundarySwatch').classList.toggle('red', a.boundaryAlert);
  $('lgBoundarySwatch').classList.toggle('cyan', !a.boundaryAlert);
  $('lgBoundaryLabel').textContent = a.boundaryAlert ? '风险 / 跨模块与测试' : '跨模块与测试';
}

function renderRightPanelEmpty(msg) {
  $('spTag').textContent = state.model ? state.model.meta.rootLabel : '未加载快照';
  $('spSym').textContent = '—';
  $('spSym').title = '';
  $('spRiskBadge').textContent = '空态';
  $('spRiskBadge').className = 'risk-badge risk-blue';
  $('spOneLiner').textContent = msg || '请从星环、搜索或快照列表中选择符号。';
  $('mFiles').textContent = '0';
  $('mConf').textContent = '0';
  $('mReview').textContent = '0';
  $('mTests').textContent = '0';
  $('evVal1').textContent = '0';
  $('evVal2').textContent = '0';
  $('evVal3').textContent = '0';
  ['evFill1', 'evFill2', 'evFill3'].forEach(id => { $(id).style.width = '0%'; });
  $('tabReview').textContent = '待核对 (0)';
  $('tabIn').textContent = '上游调用 (0)';
  $('tabOut').textContent = '下游与测试 (0)';
  $('clList').innerHTML = `<div class="cl-empty">${escapeHtml(msg || '')}</div>`;
  $('gitStrip').style.display = 'none';
  $('gitBox').style.display = 'none';
  $('spHop2Line').style.display = 'none';
  resetFocalSourceBox();
  updateDrawerToggleBadge();
  updateFooter();
}

function updateFooter() {
  const m = state.model;
  if (!m) {
    $('spFooter').textContent = '静态分析结果，非编译器/运行时证明';
    return;
  }
  const parts = ['静态分析结果，非编译器/运行时证明'];
  if (m.truncated) parts.push('图谱已截断');
  $('spFooter').textContent = parts.join(' · ');
  $('spFooter').title = m.truncated
    ? `graph.truncated = true：graph 节点仅展开 ${m.graphNodesTotal} 个；explore.symbols 共 ${m.exploreSymbolCount} 个真实符号，均可搜索。`
    : `来源：${m.meta.toolVersion ? 'CodeLattice ' + m.meta.toolVersion : 'webui.snapshot.v1'}`;
}

function renderRightPanel() {
  const a = state.analysis;
  if (!a) return;
  const f = a.focal;
  const secLabel = a.sector ? a.sector.label : (f.moduleKey || '模块');
  const langLabel = f.language || (state.model.meta.language !== 'auto' ? state.model.meta.language : f.kindLabel);
  $('spTag').textContent = `${secLabel} · ${f.kindLabel} · ${langLabel}`;
  $('spTag').title = `模块键：${f.moduleKey || ''}${f.modulePath ? ' · modulePath: ' + f.modulePath : ''}`;

  const spSym = $('spSym');
  spSym.textContent = f.name;
  spSym.title = `${f.fullLabel || f.name}\n${shortPathForHud(f.file, f.line)}${f.visibility ? '\n可见性：' + f.visibility : ''}`;

  const rb = $('spRiskBadge');
  rb.textContent = a.badge.text;
  rb.className = 'risk-badge ' + a.badge.cls;

  $('spOneLiner').textContent = a.oneLiner;
  const fPos = f.file ? shortPathForHud(f.file, f.line) : '';
  $('spSrcPos').textContent = fPos;
  $('spSrcPos').title = fPos ? `${f.file}${f.line ? ':' + f.line : ''}` : '';
  $('btnViewFocalSource').style.display = f.file ? '' : 'none';
  renderMetricsAndBars();
  renderGitBlocks();
  updateFooter();
}

function renderMetricsAndBars() {
  const a = state.analysis;
  if (!a) return;
  const m = a.metrics;
  $('mFiles').textContent = m.files;
  $('mConf').textContent = m.confirmed;
  $('mReview').textContent = m.review;
  $('mReview').style.color = m.review === 0 ? '#34d399' : '#fbbf24';
  $('mTests').textContent = m.tests;

  $('evVal1').textContent = m.confirmed;
  $('evVal2').textContent = `${m.review} 待确认`;
  $('evVal2').style.color = m.review > 0 ? '#fbbf24' : '#34d399';
  $('evVal3').textContent = m.boundary;
  $('evVal3').style.color = a.boundaryAlert ? '#ff8fa0' : '#2dd4bf';
  $('evVal3').title = `共 ${m.boundary} 条边界关联（其中关联测试符号/文件 ${m.tests} 个）`;
  $('evFill3').style.background = a.boundaryAlert
    ? 'linear-gradient(90deg,#e11d48,#fb7185)'
    : 'linear-gradient(90deg,#0ea5e9,#2dd4bf)';

  const total = m.confirmed + m.review + m.boundary;
  const w = (n) => (n > 0 && total > 0 ? Math.max(5, (n / total) * 100).toFixed(1) + '%' : '0%');
  $('evFill1').style.width = w(m.confirmed);
  $('evFill2').style.width = w(m.review);
  $('evFill3').style.width = w(m.boundary);

  $('spOneLiner').textContent = a.oneLiner;
  const hop2 = m.hop2Count || a.hop2Count || 0;
  $('spHop2Count').textContent = hop2;
  $('spHop2Line').style.display = hop2 > 0 ? 'inline-flex' : 'none';
  updateDrawerToggleBadge();
}

function renderGitBlocks() {
  const dc = state.detectChanges;
  const strip = $('gitStrip');
  if (!dc) {
    strip.style.display = 'none';
    $('gitBox').style.display = 'none';
    return;
  }
  const riskColor = (dc.risk === 'high' || dc.risk === 'critical') ? '#ff8fa0' : (dc.risk === 'medium' ? '#fcd34d' : '#6ee7b7');
  const clean = dc.changedFileCount === 0 && dc.changedSymbolCount === 0 && !dc.changedFiles.length;
  const summaryHtml = clean
    ? `<span class="gs-risk" style="color:#6ee7b7;">Git 工作区干净</span><span style="color:var(--muted);">0 个未提交改动</span>`
    : `<span class="gs-risk" style="color:${riskColor};">Git ${escapeHtml(dc.riskLabel)}</span><span>${dc.changedFileCount} 改动文件 · ${dc.changedSymbolCount} 变更符号</span>`;
  strip.innerHTML = `<span class="gs-summary">${summaryHtml}</span><button type="button" class="sp-link-btn gs-copy-evidence" id="btnCopyEvidence" title="复制紧凑 Markdown 证据包给 AI（自动排除已核对项，不含源码正文与绝对路径）">复制证据包</button>`;
  strip.title = `root: ${dc.raw?.root || (state.model && state.model.meta.root) || ''}\n风险原因：${(dc.riskReasons || []).slice(0, 4).join('；') || '—'}`;
  strip.style.display = 'flex';
}

function renderGitBox() {
  const dc = state.detectChanges;
  const box = $('gitBox');
  if (!dc || state.activeTab !== 'review' || (dc.reviewChecklist.length === 0 && dc.changedFiles.length === 0)) {
    box.style.display = 'none';
    box.innerHTML = '';
    return;
  }
  const checklistHtml = dc.reviewChecklist.map((text, i) => `
    <div class="gb-item" data-gb="${i}" title="点击展开/收起完整建议">
      <div class="gb-line">${escapeHtml(text)}</div>
      <div class="gb-full">${escapeHtml(text)}</div>
    </div>`).join('');

  const filesHtml = dc.changedFiles.length ? `
    <button type="button" class="gb-sub-toggle" id="btnToggleGbFiles">展开 ${dc.changedFiles.length} 个改动文件清单 ▾</button>
    <div class="gb-files" id="gbFilesWrap">
      ${dc.changedFiles.map(f => `<div class="gb-file-row" title="${escapeHtml(f.path)}">${escapeHtml(f.path)}${f.hunkCount != null ? ` · ${f.hunkCount} hunk` : ''} · ${escapeHtml(f.changeKind)}</div>`).join('')}
    </div>` : '';

  box.innerHTML = `<div class="gb-head">detect-changes 复核建议<span>${dc.reviewChecklist.length} 条</span></div>${checklistHtml}${filesHtml}`;
  box.style.display = 'block';

  box.querySelectorAll('.gb-item').forEach(el => {
    el.addEventListener('click', (e) => { e.stopPropagation(); el.classList.toggle('open'); });
  });
  const tgl = $('btnToggleGbFiles');
  if (tgl) {
    tgl.addEventListener('click', (e) => {
      e.stopPropagation();
      const wrap = $('gbFilesWrap');
      const open = wrap.classList.toggle('open');
      tgl.textContent = `${open ? '收起' : '展开'} ${dc.changedFiles.length} 个改动文件清单 ${open ? '▴' : '▾'}`;
    });
  }
}

function renderFilterUi() {
  const f = state.filter;
  document.querySelectorAll('.ebar').forEach(btn => {
    const c = btn.dataset.cat;
    btn.classList.toggle('active', f === c);
    btn.classList.toggle('muted', f !== 'all' && f !== c);
  });
  $('btnResetFilter').classList.toggle('show', f !== 'all');
  torus.setFilter(f);
  flow.setFilter(f);
}

function setFilterCategory(cat) {
  state.filter = (state.filter === cat) ? 'all' : cat;
  renderFilterUi();
  showToast(state.filter === 'all' ? '已恢复显示全部真实光束' : `已聚光：${CAT_NAMES[state.filter]}（再点一次恢复全部）`);
}

/* ==================== 渐进展开清单 ==================== */
function buildCrowHtml(item, tabKind) {
  const isCand = item.category === 'candidate';
  let dotCls = 'cd-white';
  if (tabKind === 'review') dotCls = item.reviewed ? 'cd-green' : (item.alert ? 'cd-red' : 'cd-amber');
  else if (isCand) dotCls = 'cd-amber';
  else if (item.category === 'boundary') dotCls = item.alert ? 'cd-red' : 'cd-cyan';

  const expanded = state.expandedRow === item.key;
  const checkBtn = tabKind === 'review'
    ? `<button type="button" class="crow-check ${item.reviewed ? 'checked' : ''}" data-check="${escapeHtml(item.key)}" title="${item.reviewed ? '取消已核对标记' : '标记为已人工核对（光束转翠绿）'}" aria-label="核对确认">✓</button>`
    : '';

  const rightTag = tabKind === 'review'
    ? (item.direction === 'in' ? '上游' : '下游')
    : (item.isTest ? '测试' : (item.isFfi ? 'FFI' : (item.category === 'candidate' ? '待核对' : (item.crossModule ? '跨模块' : (item.edgeKind === 'related' ? '关联' : '调用')))));

  const fileShort = item.fileLine || '';
  const reasonText = item.reviewed ? `${item.reasonZh}（已核对）` : item.reasonZh;
  const confText = item.confidence != null ? `置信度 ${(item.confidence * 100).toFixed(0)}%` : '未标注置信度';
  const rawLine = `${item.rawReason || item.edgeKind} · ${confText}`;
  const tipReason = `${item.fullLabel || item.name}\n${fileShort}\n原因：${item.reasonZh}\n原始编码：${item.rawReason || '(无)'}\n边类型：${item.edgeKind} · ${confText}${item.crossModule ? '\n跨模块边' : ''}`;

  return `<div class="crow ${item.reviewed ? 'done' : ''} ${expanded ? 'expanded' : ''}" data-key="${escapeHtml(item.key)}" data-other="${escapeHtml(item.otherId)}" title="单击展开原因并脉冲星环光束 · 双击设为当前焦点">
    <div class="crow-top">
      <span class="c-dot ${dotCls}"></span>
      <span class="crow-sym" title="${escapeHtml(item.fullLabel || item.name)}">${escapeHtml(item.name)}</span>
      ${checkBtn}
      <span class="crow-chevron">▾</span>
    </div>
    <div class="crow-sub"><span class="crow-file" title="${escapeHtml(fileShort)}">${escapeHtml(fileShort)}</span><span class="crow-dir">${rightTag}</span></div>
    <div class="crow-detail"><div>
      <div class="crow-reason" title="${escapeHtml(tipReason)}">${escapeHtml(reasonText)}</div>
      <div class="crow-raw" title="${escapeHtml(tipReason)}">${escapeHtml(rawLine)}</div>
      <div class="crow-src" data-crow-src="1"></div>
    </div></div>
  </div>`;
}

function renderTabsAndList() {
  renderGitBox();
  const a = state.analysis;
  if (!a) return;
  const m = a.metrics;
  $('tabReview').textContent = `待核对 (${m.review})`;
  $('tabReview').title = `共 ${m.reviewTotal} 条低置信/启发式候选边，已核对 ${m.reviewTotal - m.review} 条`;
  $('tabIn').textContent = `上游调用 (${m.inCount})`;
  $('tabOut').textContent = `下游与测试 (${m.outCount})`;

  document.querySelectorAll('.cl-tab').forEach(b => {
    const active = b.dataset.tab === state.activeTab;
    b.classList.toggle('active', active);
    b.setAttribute('aria-selected', active ? 'true' : 'false');
  });

  const list = $('clList');
  const prevScroll = list.scrollTop;
  let rows = [];
  let emptyMsg = '';
  if (state.activeTab === 'review') {
    rows = a.reviewItems;
    emptyMsg = m.reviewTotal > 0 ? `全部 ${m.reviewTotal} 条候选均已核对。` : '此焦点无低置信或启发式待核对边。';
  } else if (state.activeTab === 'in') {
    rows = a.inItems;
    emptyMsg = '当前真实 graph 边集中没有上游连接到此节点的边。';
  } else {
    rows = a.outItems;
    emptyMsg = '当前真实 graph 边集中没有此节点的下游依赖或测试边。';
  }

  if (!rows.length) {
    list.innerHTML = `<div class="cl-empty">${escapeHtml(emptyMsg)}</div>`;
  } else {
    list.innerHTML = rows.map(it => buildCrowHtml(it, state.activeTab)).join('');
  }
  list.scrollTop = prevScroll;
}

function findAnalysisItem(itemKey) {
  const a = state.analysis;
  if (!a) return null;
  return a.allItems.find(i => i.key === itemKey) || null;
}

function toggleReviewCheck(itemKey) {
  const item = findAnalysisItem(itemKey);
  if (!item || item.category !== 'candidate') return;
  const next = !item.reviewed;
  if (next) state.checkedMap[itemKey] = true;
  else delete state.checkedMap[itemKey];
  // 同步稳定 [source,target,kind] 键，保证冲击波未核对清单与证据包使用同一份核对状态
  if (item.stableKey) {
    if (next) state.checkedMap[item.stableKey] = true;
    else delete state.checkedMap[item.stableKey];
  }
  saveCheckedMap(state.checkedStorageKey, state.checkedMap);

  item.reviewed = next;
  for (const it of state.analysis.allItems) {
    if (it.stableKey && it.stableKey === item.stableKey) {
      it.reviewed = next;
      torus.setReviewedForItem(it.key, next);
      flow.markReviewed(it.key, next);
    }
  }
  state.analysis.pendingItems = state.analysis.reviewItems.filter(i => !i.reviewed);
  state.analysis.metrics.review = state.analysis.pendingItems.length;
  state.analysis.oneLiner = computeOneLiner(state.analysis);

  torus.setReviewedForItem(itemKey, next);
  flow.markReviewed(itemKey, next);
  renderMetricsAndBars();

  $('tabReview').textContent = `待核对 (${state.analysis.metrics.review})`;
  updateDrawerToggleBadge();

  // 仅原地更新该行 DOM，保持列表顺序与滚动位置稳定（可再次点击取消勾选）
  const row = $('clList').querySelector(`.crow[data-key="${CSS.escape(itemKey)}"]`);
  if (row) {
    row.classList.toggle('done', next);
    const dot = row.querySelector('.c-dot');
    if (dot) dot.className = 'c-dot ' + (next ? 'cd-green' : (item.alert ? 'cd-red' : 'cd-amber'));
    const btn = row.querySelector('.crow-check');
    if (btn) {
      btn.classList.toggle('checked', next);
      btn.title = next ? '取消已核对标记' : '标记为已人工核对（光束转翠绿）';
    }
    const rs = row.querySelector('.crow-reason');
    if (rs) rs.textContent = next ? `${item.reasonZh}（已核对）` : item.reasonZh;
  }
  if (state.drawerMode === 'impact') renderImpactPanel();
}

function bindChecklistEvents() {
  const list = $('clList');
  list.addEventListener('click', (e) => {
    const checkBtn = e.target.closest('[data-check]');
    if (checkBtn) {
      e.stopPropagation();
      toggleReviewCheck(checkBtn.dataset.check);
      return;
    }
    // 源码区内部点击不触发折叠；复制/跳转按钮自身亦 stopPropagation
    if (e.target.closest('.src-box')) return;
    const row = e.target.closest('.crow');
    if (!row) return;
    const key = row.dataset.key;
    const item = findAnalysisItem(key);
    const wasExpanded = state.expandedRow === key;
    state.expandedRow = wasExpanded ? null : key;
    list.querySelectorAll('.crow').forEach(r => r.classList.toggle('expanded', r.dataset.key === state.expandedRow));
    if (!wasExpanded && item) loadCrowSource(row, item);
    if (item) {
      if (state.view !== 0) setView(0);
      torus.pulseForItem(item.key, item.otherId);
      row.classList.add('pulsing');
      setTimeout(() => row.classList.remove('pulsing'), 1300);
    }
  });
  list.addEventListener('dblclick', (e) => {
    if (e.target.closest('[data-check], .src-box')) return;
    const row = e.target.closest('.crow');
    if (!row) return;
    const otherId = row.dataset.other;
    if (otherId) {
      focusTarget(otherId);
      showToast(`已切换焦点到关联符号`);
    }
  });
}

/* ==================== 源码透视（原生 pre + 行号 + 目标行淡蓝高亮，textContent 防 XSS） ==================== */
async function copyTextToClipboard(text) {
  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch (e) { /* 回退 execCommand */ }
  try {
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    const okCopy = document.execCommand('copy');
    document.body.removeChild(ta);
    return okCopy;
  } catch (e) {
    return false;
  }
}

function createSourceView(data, noteLabel) {
  const box = document.createElement('div');
  box.className = 'src-box';
  box.dataset.file = data.file || '';
  box.dataset.line = String(data.line || 0);
  box.dataset.startLine = String(data.startLine || 0);

  const head = document.createElement('div');
  head.className = 'src-head';
  const fileSpan = document.createElement('span');
  fileSpan.className = 'src-file';
  const posText = `${data.file}:${data.line}`;
  fileSpan.textContent = noteLabel ? `${noteLabel} · ${posText}` : posText;
  fileSpan.title = posText;

  const ops = document.createElement('span');
  ops.className = 'src-ops';
  const copyBtn = document.createElement('button');
  copyBtn.type = 'button';
  copyBtn.className = 'src-op src-copy-btn';
  copyBtn.textContent = '复制位置';
  copyBtn.textContent = '⧉ 复制位置';
  copyBtn.title = `复制相对位置 ${posText}`;
  copyBtn.addEventListener('click', async (e) => {
    e.stopPropagation();
    e.preventDefault();
    await copyTextToClipboard(posText);
    box.dataset.copied = posText;
    copyBtn.textContent = '✓ 已复制';
    showToast(`已复制位置：${posText}`);
    setTimeout(() => { if (copyBtn.isConnected) copyBtn.textContent = '⧉ 复制位置'; }, 1200);
  });
  const openLink = document.createElement('a');
  openLink.className = 'src-op src-vscode-link';
  openLink.href = data.editorUrl || '#';
  openLink.target = '_blank';
  openLink.rel = 'noopener noreferrer';
  openLink.textContent = '↗ VS Code';
  openLink.title = data.editorUrl || '';
  openLink.addEventListener('click', (e) => {
    e.stopPropagation();
  });
  ops.appendChild(copyBtn);
  ops.appendChild(openLink);
  head.appendChild(fileSpan);
  head.appendChild(ops);

  const pre = document.createElement('pre');
  pre.className = 'src-pre';
  const lines = Array.isArray(data.lines) ? data.lines : [];
  const targetLine = Number(data.line);
  const startLine = Number(data.startLine) || 1;
  lines.forEach((lnText, idx) => {
    const lineNo = startLine + idx;
    const rowSpan = document.createElement('span');
    rowSpan.className = 'src-line' + (lineNo === targetLine ? ' is-target' : '');
    rowSpan.dataset.lineno = String(lineNo);
    const lnSpan = document.createElement('span');
    lnSpan.className = 'src-ln';
    lnSpan.textContent = String(lineNo);
    const txtSpan = document.createElement('span');
    txtSpan.className = 'src-text';
    txtSpan.textContent = lnText == null ? '' : String(lnText);
    rowSpan.appendChild(lnSpan);
    rowSpan.appendChild(txtSpan);
    pre.appendChild(rowSpan);
  });

  box.appendChild(head);
  box.appendChild(pre);
  return box;
}

function renderSourceMessage(container, msg) {
  container.innerHTML = '';
  const div = document.createElement('div');
  div.className = 'src-msg';
  div.textContent = msg;
  container.appendChild(div);
}

async function fetchSourceInto(container, file, line, context, noteLabel, stillValid) {
  if (!container || !file) return;
  const token = (container._srcToken = {});
  const isCurrent = () => container._srcToken === token && container.isConnected && (!stillValid || stillValid());
  renderSourceMessage(container, '读取源码中…');

  const sid = state.currentSnapshotId || (state.model && state.model.meta && state.model.meta.id);
  if (!state.serverOnline || !sid || String(sid).startsWith('local:')) {
    if (isCurrent()) renderSourceMessage(container, '源码透视需连接本地观测服务（离线本地 JSON 模式不读取文件系统）。');
    return;
  }

  try {
    const data = await api.getSource(sid, { file, line: line > 0 ? line : 1, context }, { timeoutMs: 10000 });
    if (!isCurrent()) return;
    if (!data || !Array.isArray(data.lines)) {
      renderSourceMessage(container, '源码响应格式无效');
      return;
    }
    container.innerHTML = '';
    container.appendChild(createSourceView(data, noteLabel));
  } catch (err) {
    if (!isCurrent() || (err && err.code === 'aborted')) return;
    const msg = ((err && err.message) || '读取失败') + (err && err.hint ? `（${err.hint}）` : '');
    renderSourceMessage(container, `源码暂不可读：${msg}`);
  }
}

function loadCrowSource(row, item) {
  if (!row || !item) return;
  const srcBox = row.querySelector('[data-crow-src]');
  if (!srcBox) return;
  if (!item.file) {
    renderSourceMessage(srcBox, '该关联符号无本地源文件位置（可能为外部 / 标准库符号）。');
    return;
  }
  const key = row.dataset.key;
  // item.line 是关联符号的定义行，标注「定义位置」避免误解为调用发生行
  fetchSourceInto(srcBox, item.file, item.line || 1, 7, '定义位置',
    () => row.classList.contains('expanded') && state.expandedRow === key);
}

function resetFocalSourceBox() {
  state.focalSourceOpen = false;
  const box = $('spInlineSourceBox');
  if (box) { box.style.display = 'none'; box.innerHTML = ''; box._srcToken = {}; }
  const btn = $('btnViewFocalSource');
  if (btn) {
    btn.textContent = '‹/› 查看源码';
    btn.classList.remove('active');
  }
  const a = state.analysis;
  const f = a ? a.focal : null;
  if (btn && state.model) btn.style.display = f && f.file ? '' : 'none';
}

function toggleFocalSource() {
  const a = state.analysis;
  const f = a ? a.focal : null;
  if (!f || !f.file) {
    showToast('当前焦点没有本地源文件位置，无法透视源码', 'warn');
    return;
  }
  const box = $('spInlineSourceBox');
  const btn = $('btnViewFocalSource');
  if (state.focalSourceOpen) {
    resetFocalSourceBox();
    return;
  }
  state.focalSourceOpen = true;
  btn.textContent = '‹/› 收起源码';
  btn.classList.add('active');
  box.style.display = 'block';
  const focalId = f.id;
  fetchSourceInto(box, f.file, f.line || 1, 7, '焦点定义位置',
    () => state.focalSourceOpen && !!state.analysis && state.analysis.focal.id === focalId);
}

/* ==================== 热点 / 变更快速切换器 ==================== */
function buildQuickList() {
  const m = state.model;
  if (!m) {
    state.quickList = [];
    $('quickCurrent').textContent = '热点 / 变更';
    return;
  }
  const dc = state.detectChanges;
  const gitItems = [];
  const seen = new Set();

  if (dc && dc.symbolNodeIds.length) {
    for (const nodeId of dc.symbolNodeIds) {
      const node = m.nodesById.get(nodeId);
      if (!node || seen.has(nodeId)) continue;
      seen.add(nodeId);
      const cs = dc.getChangeByNodeId(nodeId);
      const high = (cs && cs.risk && (cs.risk === 'high' || cs.risk === 'critical')) || dc.risk === 'high' || dc.risk === 'critical';
      gitItems.push({
        id: nodeId,
        name: node.name,
        isGit: true,
        high,
        kindText: cs ? cs.changeKindZh : '修改',
        meta: cs && cs.callerCount != null ? `${cs.callerCount} 调用方` : (cs ? cs.kind : 'Git'),
        fileLine: shortFileWithLine(node.file, node.line),
        fullTitle: `${node.name}\n${node.file || ''}${node.line ? ':' + node.line : ''}\nGit 改动：${cs ? cs.changeKindZh + ' · ' + cs.changePartZh : '变更文件内符号'}\n快照整体 Git 风险：${dc.riskLabel}`
      });
    }
  }

  const hotItems = [];
  for (const n of m.quickHotspots) {
    if (n.kind !== 'symbol' || seen.has(n.id)) continue; // 快速切换器专注真实符号热点
    seen.add(n.id);
    const meta = n.fanIn != null || n.fanOut != null
      ? `入${n.fanIn ?? 0} 出${n.fanOut ?? 0}`
      : `${n.inDegree}入 ${n.outDegree}出`;
    hotItems.push({
      id: n.id,
      name: n.name,
      isGit: false,
      kindText: '热点',
      meta,
      fileLine: shortFileWithLine(n.file, n.line),
      fullTitle: `${n.fullLabel || n.name}\n${n.file || ''}${n.line ? ':' + n.line : ''}\n真实扇入/扇出：fanIn=${n.fanIn ?? n.inDegree} fanOut=${n.fanOut ?? n.outDegree}`
    });
  }

  // 前 4 个 Git 变更符号置顶 + 真实热点补齐到 8 个（无 Git 改动时展示 8 个真实热点）
  const gitHead = gitItems.slice(0, 4);
  const restHot = hotItems.filter(h => !gitHead.some(g => g.id === h.id));
  const navList = [...gitHead, ...restHot].slice(0, 8);

  state.quickList = navList;
  state.quickMenuData = { gitItems: gitItems.slice(0, 8), hotItems: m.quickHotspots.filter(n => n.kind === 'symbol').map(n => ({
    id: n.id, name: n.name, isGit: false, kindText: '热点',
    meta: n.fanIn != null || n.fanOut != null ? `入${n.fanIn ?? 0} 出${n.fanOut ?? 0}` : `${n.inDegree}入 ${n.outDegree}出`,
    fileLine: shortFileWithLine(n.file, n.line),
    fullTitle: `${n.fullLabel || n.name}\n${n.file || ''}${n.line ? ':' + n.line : ''}`
  })) };

  const idx = state.analysis ? navList.findIndex(q => q.id === state.analysis.focal.id) : -1;
  state.quickIndex = idx >= 0 ? idx : 0;
  renderQuickMenu();
  updateQuickActiveUi();
}

function renderQuickMenu() {
  const menu = $('quickMenu');
  const m = state.model;
  // 首行固定为「架构体检」无框下拉项，不新增任何顶栏按钮盒
  const auditHeadHtml = `<button type="button" class="sc-menu-item qm-audit-item" id="qmAuditItem" role="menuitem" title="基于全量真实 CALLS 边检测模块互调、高扇入枢纽、边界聚集与疑似孤岛">
      <span class="qmi-left"><span class="qmi-name">架构体检</span></span><span class="qmi-right">全量 CALLS</span>
    </button><div class="qm-sep"></div>`;
  const bindAuditEntry = () => {
    const ab = $('qmAuditItem');
    if (ab) ab.addEventListener('click', (e) => {
      e.stopPropagation();
      closeQuickMenu();
      runAudit();
    });
  };
  if (!m) {
    menu.innerHTML = auditHeadHtml + '<div class="qm-head">请先加载快照</div>';
    bindAuditEntry();
    return;
  }
  const dc = state.detectChanges;
  const navList = state.quickList || [];
  const renderItem = (q, i, showKey) => {
    const active = state.analysis && q.id === state.analysis.focal.id;
    const badge = q.isGit ? `<span class="git-badge-mini ${q.high ? 'high' : ''}">Git 改动</span>` : '';
    const kHtml = showKey && i < 5 ? `<span class="qmi-right" title="快捷键 ${i + 1}">${i + 1}</span>` : `<span class="qmi-right">${escapeHtml(q.meta)}</span>`;
    return `<button type="button" class="sc-menu-item ${active ? 'active' : ''}" data-qid="${escapeHtml(q.id)}" role="menuitem" title="${escapeHtml(q.fullTitle || q.name)}">
      <span class="qmi-left">${badge}<span class="qmi-name">${escapeHtml(q.name)}</span></span>
      ${kHtml}
    </button>`;
  };

  let html = '';
  const gitCountInNav = navList.filter(q => q.isGit).length;
  if (gitCountInNav > 0) html += `<div class="qm-head">Git 本地改动符号（风险：${escapeHtml(dc.riskLabel)} · 共 ${dc.changedFileCount} 改动文件）</div>`;
  navList.forEach((q, i) => {
    if (i === gitCountInNav && gitCountInNav > 0) html += `<div class="qm-head" style="border-top:1px solid var(--line);margin-top:3px;">连接热点符号</div>`;
    html += renderItem(q, i, true);
  });

  if (dc && dc.changedFileCount === 0 && !dc.changedSymbolCount) {
    html += `<div class="qm-foot">已检查本地 Git：当前无未提交改动（风险 ${escapeHtml(dc.riskLabel)}）。</div>`;
  } else if (!dc) {
    html += `<div class="qm-foot"><button type="button" class="pp-link" id="qmRunDc">运行 detect-changes 查本地 Git 改动 →</button></div>`;
  }

  menu.innerHTML = auditHeadHtml + html;
  bindAuditEntry();
  menu.querySelectorAll('[data-qid]').forEach(btn => {
    btn.addEventListener('click', (e) => {
      e.stopPropagation();
      const id = btn.dataset.qid;
      closeQuickMenu();
      focusTarget(id);
      const idx = navList.findIndex(q => q.id === id);
      if (idx >= 0) state.quickIndex = idx;
    });
  });
  const runBtn = $('qmRunDc');
  if (runBtn) {
    runBtn.addEventListener('click', (e) => {
      e.stopPropagation();
      closeQuickMenu();
      runDetectChanges();
    });
  }
}

function updateQuickActiveUi() {
  if (!state.model) return;
  const navList = state.quickList || [];
  const curId = state.analysis ? state.analysis.focal.id : '';
  const idx = navList.findIndex(q => q.id === curId);
  if (idx >= 0) state.quickIndex = idx;
  const cur = state.quickList[state.quickIndex];
  $('quickCurrent').textContent = cur && cur.isGit ? 'Git 改动' : '热点 / 变更';
  $('quickMenu').querySelectorAll('.sc-menu-item[data-qid]').forEach(el => {
    el.classList.toggle('active', el.dataset.qid === curId);
  });
}

function stepQuick(delta) {
  const list = state.quickList || [];
  if (!list.length) {
    if (!state.model) showToast('请先加载项目快照');
    return;
  }
  const curIdx = state.analysis ? list.findIndex(q => q.id === state.analysis.focal.id) : -1;
  const base = curIdx >= 0 ? curIdx : state.quickIndex;
  const next = ((base + delta) % list.length + list.length) % list.length;
  state.quickIndex = next;
  focusTarget(list[next].id, { keepFilter: false });
}

function openQuickMenu() {
  renderQuickMenu();
  $('quickMenu').classList.add('open');
  $('scPill').classList.add('open');
  $('btnQuickMenu').setAttribute('aria-expanded', 'true');
}
function closeQuickMenu() {
  $('quickMenu').classList.remove('open');
  $('scPill').classList.remove('open');
  $('btnQuickMenu').setAttribute('aria-expanded', 'false');
}

/* ==================== 一键架构体检（/audit -> 右抽屉 4 类问题 -> 星环 setSpotlight） ==================== */
function clearSpotlightState() {
  const had = !!state.spotlight;
  state.spotlight = null;
  torus.clearSpotlight();
  if (had && state.drawerMode === 'impact') {
    state.drawerMode = 'symbol';
    syncDrawerModeUi();
  } else if (had && state.drawerMode === 'audit' && $('sidePanel').classList.contains('audit-mode')) {
    renderAuditPanel();
  }
}

async function runAudit() {
  if (!state.model) {
    showToast('请先加载项目快照，再执行架构体检', 'warn');
    return;
  }
  const sid = state.currentSnapshotId || (state.model.meta && state.model.meta.id);
  if (!state.serverOnline || !sid || String(sid).startsWith('local:')) {
    showToast('架构体检需要连接本地观测服务并加载服务端快照（离线 JSON 不伪造全仓体检）', 'warn');
    return;
  }

  state.drawerMode = 'audit';
  setDrawerOpen(true, { silent: true });
  syncDrawerModeUi();

  if (state.auditAbort) { try { state.auditAbort.abort(); } catch (e) {} }
  const ctrl = new AbortController();
  state.auditAbort = ctrl;
  const seq = ++state.auditSeq;
  state.auditLoading = true;
  state.auditError = '';
  renderAuditPanel();

  try {
    const data = await api.auditSnapshot(sid, { signal: ctrl.signal, timeoutMs: 20000 });
    if (ctrl.signal.aborted || seq !== state.auditSeq || state.currentSnapshotId !== sid) return;
    state.auditResult = (data && typeof data === 'object') ? data : null;
    state.auditLoading = false;
    state.auditError = '';
    // 把证据端点真实节点登记进内存 model，确保 3,200 主图外的符号也能在星环拥有真实实体星
    if (state.model && state.auditResult && Array.isArray(state.auditResult.nodes)) {
      for (const n of state.auditResult.nodes) {
        if (n && n.id) ensureRemoteNodeRegistered(state.model, n, n.id);
      }
    }
    renderAuditPanel();
  } catch (err) {
    if (ctrl.signal.aborted || seq !== state.auditSeq || state.currentSnapshotId !== sid) return;
    state.auditLoading = false;
    state.auditError = ((err && err.message) || '体检请求失败') + (err && err.hint ? `（${err.hint}）` : '');
    renderAuditPanel();
    showToast(state.auditError, 'warn');
  }
}

function renderAuditPanel() {
  const box = $('auditPanel');
  if (!box || state.drawerMode !== 'audit') return;
  const spotKey = state.spotlight ? state.spotlight.key : '';

  let html = `<div class="au-topbar">
    <span class="au-scope">全量 CALLS 边实算 · 点击条目星环聚光</span>
    <span class="au-top-ops">${state.spotlight ? '<button type="button" class="au-link au-clear-spot" id="auClearSpot">清除聚光</button>' : ''}</span>
  </div>`;

  const d = state.auditResult;
  if (!d && state.auditLoading) {
    box.innerHTML = html + '<div class="au-empty">正在基于全量调用索引计算 4 类架构线索…</div>';
    return;
  }
  if (!d && state.auditError) {
    const rootPath = state.model && state.model.meta ? state.model.meta.root : '';
    const canReanalyze = state.serverOnline && rootPath && !String(rootPath).startsWith('<') && /callsTail|旧版|截断/i.test(state.auditError);
    const reBtn = canReanalyze
      ? '<button type="button" class="sp-action-chip" id="auReanalyzeBtn" title="重新分析当前项目以升级完整调用索引与依赖权重">↻ 一键重新分析升级</button>'
      : '';
    box.innerHTML = html + `<div class="au-error">${escapeHtml(state.auditError)}</div>
      <div style="padding:2px 6px;display:flex;align-items:center;gap:10px;flex-wrap:wrap;">${reBtn}<button type="button" class="au-link" id="auRetryBtn">重试体检</button></div>`;
    return;
  }
  if (!d) {
    box.innerHTML = html + '<div class="au-empty">尚未生成体检结果。</div>';
    return;
  }

  const labelById = new Map();
  for (const n of (d.nodes || [])) {
    if (n && n.id) labelById.set(n.id, n.label || n.name || n.id);
  }
  const groups = [
    { key: 'cycles', title: '模块互调', tag: '双向调用', hint: '模块 A→B 与 B→A 真实 CALLS 均大于 0（已排除 imports / related）', dot: 'amber', items: Array.isArray(d.cycles) ? d.cycles : [] },
    { key: 'hubs', title: '高扇入枢纽', tag: '核心依赖', hint: '去重外部调用模块数 ≥ 4（同模块多符号只计一次）', dot: 'blue', items: Array.isArray(d.hubs) ? d.hubs : [] },
    { key: 'risks', title: '边界聚集', tag: '边界 / 待核对', hint: '按调用方模块统计 FFI、已知跨语言、低置信及启发式调用', dot: 'cyan', items: Array.isArray(d.risks) ? d.risks : [] },
    { key: 'islands', title: '疑似孤岛', tag: '静态线索，非死代码证明', hint: '静态线索，非死代码证明（含本地符号且外部模块 CALLS 入边为 0）', dot: 'muted', items: Array.isArray(d.islands) ? d.islands : [] }
  ];
  // 四组按问题数量降序排列（同数量保持固定顺序）
  groups.forEach((g, i) => { g._ord = i; });
  groups.sort((a, b) => (b.items.length - a.items.length) || (a._ord - b._ord));

  if (state.auditLoading) html += '<div class="au-more">正在后台刷新最新体检结果…</div>';
  else if (state.auditError) html += `<div class="au-more" style="color:#fcd34d;">刷新提示：${escapeHtml(state.auditError)}</div>`;

  for (const g of groups) {
    html += `<div class="au-group" data-au-group="${g.key}">
      <div class="au-group-head">
        <span class="au-group-title"><i class="au-dot ${g.dot}"></i>${escapeHtml(g.title)}<span class="au-cnt" data-au-count="${g.key}">${g.items.length}</span></span>
        <span class="au-group-tag">${escapeHtml(g.tag)}</span>
      </div>
      <div class="au-group-hint ${g.key === 'islands' ? 'island-note' : ''}">${escapeHtml(g.hint)}</div>`;

    if (!g.items.length) {
      html += '<div class="au-more" style="padding:2px 8px 4px;">本次未发现该类线索</div>';
    } else {
      const cap = 40;
      g.items.slice(0, cap).forEach((item, idx) => {
        const active = spotKey === `${g.key}:${idx}`;
        let name = '', meta = '', sub = '', title = '';
        if (g.key === 'cycles') {
          name = `${item.a} ⇄ ${item.b}`;
          meta = `${item.a}→${item.b} ${item.ab} 条 · ${item.b}→${item.a} ${item.ba} 条`;
          sub = `共 ${item.ab + item.ba} 条跨模块互调 CALLS`;
          title = `${name}\n双向琥珀光束：保证两个方向都有代表性真实边`;
        } else if (g.key === 'hubs') {
          name = labelById.get(item.id) || item.id;
          meta = `扇入 ${item.fanIn} · ${item.callerModules} 个外部调用模块`;
          const nb = (d.nodes || []).find(n => n && n.id === item.id);
          sub = nb && nb.file ? `${nb.file}${nb.line ? ':' + nb.line : ''}` : item.id;
          title = `${name}\n${sub}\n多方向真实汇入光束`;
        } else if (g.key === 'risks') {
          name = item.module;
          meta = `FFI ${item.ffi} · 跨语言 ${item.crossLang} · 待核对 ${item.review}`;
          sub = `按调用方模块统计 · 代表证据 ${item.edges ? item.edges.length : 0} 条`;
          title = `${item.module} 边界聚集\n青色边界光束高亮代表性 CALLS 证据`;
        } else {
          name = item.module;
          meta = `${item.symbolCount} 个本地符号 · 外部 CALLS 入边 0`;
          sub = '静态线索，非死代码证明（仅高亮模块星点）';
          title = `${item.module} 疑似孤岛\n静态线索，非死代码证明：仅点亮该模块真实星点，不绘制虚构边`;
        }
        html += `<button type="button" class="au-item ${active ? 'active' : ''}" data-au-kind="${g.key}" data-au-idx="${idx}" title="${escapeHtml(title)}">
          <div class="au-item-top"><i class="au-dot ${g.dot}"></i><span class="au-item-name">${escapeHtml(name)}</span></div>
          <div class="au-item-meta">${escapeHtml(meta)}</div>
          <div class="au-item-sub">${escapeHtml(sub)}</div>
        </button>`;
      });
      if (g.items.length > cap) html += `<div class="au-more">仅展示前 ${cap} 条，共 ${g.items.length} 条（统计数字为全量实算）</div>`;
    }
    html += '</div>';
  }

  box.innerHTML = html;
}

function spotlightAuditItem(kind, idx) {
  const d = state.auditResult;
  if (!d || !state.model) return false;
  const list = Array.isArray(d[kind]) ? d[kind] : [];
  const item = list[idx];
  if (!item) return false;

  // 先登记所有证据节点，确保星环 _ensureNodeStar 对主图外真实节点也能定位实体星
  if (Array.isArray(d.nodes)) {
    for (const n of d.nodes) {
      if (n && n.id && !state.model.nodesById.has(n.id)) ensureRemoteNodeRegistered(state.model, n, n.id);
    }
  }

  if (state.view !== 0) setView(0);

  let nodeIds = [];
  let edges = [];
  let tone = 'amber';
  let label = '';
  if (kind === 'cycles') {
    edges = Array.isArray(item.edges) ? item.edges : [];
    tone = 'amber';
    label = `${item.a} ⇄ ${item.b}`;
    nodeIds = edges.flatMap(e => [e.source, e.target]);
  } else if (kind === 'hubs') {
    edges = Array.isArray(item.edges) ? item.edges : [];
    tone = 'blue';
    const nb = (d.nodes || []).find(n => n && n.id === item.id);
    label = nb ? nb.label : item.id;
    nodeIds = [item.id, ...edges.flatMap(e => [e.source, e.target])];
  } else if (kind === 'risks') {
    edges = Array.isArray(item.edges) ? item.edges : [];
    tone = 'cyan';
    label = `${item.module} 边界聚集`;
    nodeIds = edges.flatMap(e => [e.source, e.target]);
  } else if (kind === 'islands') {
    // 孤岛只高亮模块真实星点，绝不传 edges、不画虚构边
    edges = [];
    tone = 'amber';
    label = `${item.module}（疑似孤岛）`;
    nodeIds = Array.isArray(item.nodeIds) && item.nodeIds.length ? item.nodeIds : [item.nodeId];
  } else {
    return false;
  }

  state.spotlight = { kind, idx, key: `${kind}:${idx}`, label };
  torus.setSpotlight({ kind, label, nodeIds, edges, tone });
  renderAuditPanel();
  showToast(kind === 'islands'
    ? `已高亮疑似孤岛模块「${item.module}」星点（静态线索，非死代码证明）`
    : `已在星环聚光「${label}」真实光束`);
  return true;
}

function bindAuditPanelEvents() {
  $('auditPanel').addEventListener('click', (e) => {
    const clearBtn = e.target.closest('#auClearSpot');
    if (clearBtn) {
      e.stopPropagation();
      clearSpotlightState();
      renderAuditPanel();
      return;
    }
    const reanalyzeBtn = e.target.closest('#auReanalyzeBtn');
    if (reanalyzeBtn) {
      e.stopPropagation();
      const m = state.model && state.model.meta;
      if (!m || !m.root || String(m.root).startsWith('<')) return;
      $('analyzePathInput').value = m.root;
      if (m.workspaceMode) setWorkspaceMode(true);
      else {
        setWorkspaceMode(false);
        if (m.language && DEFAULT_LANGS.includes(m.language)) $('analyzeLangSelect').value = m.language;
      }
      openProjectPopover();
      startAnalyzeFlow();
      return;
    }
    const retryBtn = e.target.closest('#auRetryBtn');
    if (retryBtn) {
      e.stopPropagation();
      runAudit();
      return;
    }
    const itemBtn = e.target.closest('.au-item');
    if (!itemBtn) return;
    e.stopPropagation();
    spotlightAuditItem(itemBtn.dataset.auKind, parseInt(itemBtn.dataset.auIdx, 10) || 0);
  });
}

/* ==================== B1 最短调用路径 / 追到入口与 FFI ==================== */
function currentServerSnapshotId() {
  if (!state.model) return null;
  const sid = state.currentSnapshotId || (state.model.meta && state.model.meta.id);
  if (!sid || String(sid).startsWith('local:')) return null;
  return String(sid);
}

function exitPathTargetPick() {
  state.pathFromId = null;
  const inp = $('searchInput');
  if (inp && inp.placeholder !== DEFAULT_SEARCH_PLACEHOLDER) inp.placeholder = DEFAULT_SEARCH_PLACEHOLDER;
  flow.setPicking(false);
}

function clearPathStateOnly() {
  state.pathChain = null;
  state.pathSeq += 1;
  if (state.pathAbort) { try { state.pathAbort.abort(); } catch (e) {} state.pathAbort = null; }
  exitPathTargetPick();
  flow.setPath(null);
}

function clearPathChain() {
  clearPathStateOnly();
  clearSpotlightState();
}

function startPathTargetPick() {
  if (!state.model || !state.analysis || !state.analysis.focal) {
    showToast('请先选择一个起点符号，再选择调用终点', 'warn');
    return;
  }
  if (state.pathFromId) {
    exitPathTargetPick();
    showToast('已取消终点选择');
    return;
  }
  const sid = currentServerSnapshotId();
  if (!sid) {
    showToast('最短路径追踪需要连接本地观测服务并加载服务端快照（离线 JSON 不伪造全仓路径）', 'warn');
    return;
  }
  const fromId = state.analysis.focal.id;
  const fromName = state.analysis.focal.name;
  state.pathFromId = fromId;
  flow.setPicking(true);
  const inp = $('searchInput');
  inp.value = '';
  inp.placeholder = '选择调用终点…';
  inp.focus();
  showToast(`起点已保留为「${fromName}」，请在顶栏输入并选择调用终点（Esc 取消）`);
}

async function runTraceFromCurrent() {
  if (!state.model || !state.analysis || !state.analysis.focal) {
    showToast('请先选择要追踪的符号', 'warn');
    return false;
  }
  const fromId = state.analysis.focal.id;
  exitPathTargetPick();
  return fetchAndApplyPath({ from: fromId });
}

function tracePathBetween(fromId, toId) {
  exitPathTargetPick();
  return fetchAndApplyPath({ from: fromId, to: toId });
}

async function fetchAndApplyPath(params) {
  const sid = currentServerSnapshotId();
  if (!sid) {
    showToast('路径追踪需要连接本地观测服务', 'warn');
    return false;
  }
  if (state.pathAbort) { try { state.pathAbort.abort(); } catch (e) {} }
  const ctrl = new AbortController();
  state.pathAbort = ctrl;
  const seq = ++state.pathSeq;
  const modelAtStart = state.model;

  try {
    const bodyParams = { from: params.from, maxDepth: 6 };
    if (params.to) bodyParams.to = params.to;
    const data = await api.getPath(sid, bodyParams, { signal: ctrl.signal, timeoutMs: 15000 });
    if (ctrl.signal.aborted || seq !== state.pathSeq || state.model !== modelAtStart || currentServerSnapshotId() !== sid) return false;
    if (!data || !data.mode || !Array.isArray(data.nodes) || !data.nodes.length) {
      showToast(params.to ? '6 跳内未找到到该终点的真实 CALLS 链路' : '6 跳内未找到可达的入口或 FFI 边界', 'warn');
      return false;
    }

    for (const n of data.nodes) {
      if (n && n.id) ensureRemoteNodeRegistered(state.model, n, n.id);
    }
    const chain = {
      mode: data.mode,
      fromId: params.from,
      toId: params.to || null,
      nodes: data.nodes,
      edges: Array.isArray(data.edges) ? data.edges : []
    };
    state.pathChain = chain;
    flow.setPath(chain);
    setView(1);
    applyPathSpotlight(chain);

    const hops = chain.edges.length;
    const firstLbl = chain.nodes[0] ? (chain.nodes[0].label || chain.nodes[0].id) : '';
    const lastLbl = chain.nodes[chain.nodes.length - 1] ? (chain.nodes[chain.nodes.length - 1].label || chain.nodes[chain.nodes.length - 1].id) : '';
    if (chain.mode === 'entry') showToast(`已追到入口 ${firstLbl}（${hops} 跳），Tab 切回星环查看连续光轨`);
    else if (chain.mode === 'ffi') showToast(`已追到 FFI 边界 ${lastLbl}（${hops} 跳），Tab 切回星环查看连续光轨`);
    else showToast(`最短调用链 ${hops} 跳（${chain.nodes.length} 个符号），Tab 切星环保留光轨`);
    return true;
  } catch (err) {
    if (!err || err.code === 'aborted' || seq !== state.pathSeq) return false;
    const msg = ((err && err.message) || '路径请求失败') + (err && err.hint ? `（${err.hint}）` : '');
    showToast(`路径追踪失败：${msg}`, 'warn');
    return false;
  }
}

function applyPathSpotlight(chain) {
  const nodeIds = chain.nodes.map(n => n.id);
  const tone = chain.mode === 'ffi' ? 'cyan' : (chain.mode === 'entry' ? 'amber' : 'blue');
  const label = chain.nodes.length >= 2
    ? `${chain.nodes[0].label || chain.nodes[0].id} → ${chain.nodes[chain.nodes.length - 1].label || chain.nodes[chain.nodes.length - 1].id}`
    : (chain.nodes[0] ? (chain.nodes[0].label || chain.nodes[0].id) : '路径');
  const nodeColors = {};
  if (nodeIds.length) {
    nodeColors[nodeIds[0]] = chain.mode === 'entry' ? '#fbbf24' : '#38bdf8';
    nodeColors[nodeIds[nodeIds.length - 1]] = chain.mode === 'ffi' ? '#2dd4bf' : '#fbbf24';
  }
  state.spotlight = { kind: 'path', key: `path:${chain.mode}:${nodeIds.join('>')}`, label };
  torus.setSpotlight({ kind: 'path', label, tone, nodeIds, edges: chain.edges, nodeColors, continuous: true });
}

/* ==================== B2 提交前冲击波 + B3 一键复制证据包 ==================== */
function fallbackNodeRec(id, impNodes) {
  const rec = state.model && state.model.nodesById.get(id);
  if (rec) return rec;
  const n = (impNodes || []).find(x => x && x.id === id);
  return {
    id, name: (n && (n.label || n.name)) || id, file: (n && n.file) || '', line: (n && n.line) || null,
    moduleKey: '', language: '', isTest: isTestPath((n && n.file) || ''), isFfi: !!(n && n.ffi), kind: 'symbol'
  };
}

function getImpactBundle() {
  const dc = state.detectChanges;
  if (!dc) return { dc: null, imp: null, changedSymbols: [], uncheckedCalls: [], testItems: [], callEdgeTotal: 0, changedIds: [], hop1: [], hop2: [] };
  const imp = dc.impact && typeof dc.impact === 'object' ? dc.impact : null;
  const impNodes = (imp && Array.isArray(imp.nodes)) ? imp.nodes : [];
  const changedIds = imp ? [...new Set((imp.matchedIds || []).filter(Boolean).map(String))] : (dc.symbolNodeIds || []).slice();
  const hop1 = imp ? (imp.hop1 || []).map(String).filter(id => !changedIds.includes(id)) : [];
  const hop2 = imp ? (imp.hop2 || []).map(String).filter(id => !changedIds.includes(id) && !hop1.includes(id)) : [];

  // 收集冲击波真实 CALLS 边（有全量 impact 用 impact.edges；无完整索引时回退本地已加载入边，绝不伪造边）
  const rawEdges = [];
  const seenE = new Set();
  const pushEdge = (s, t, kind, confidence, reason) => {
    if (!s || !t || s === t) return;
    const sk = stableCheckKey(s, t, kind || 'calls');
    if (seenE.has(sk)) return;
    seenE.add(sk);
    rawEdges.push({ source: String(s), target: String(t), kind: kind || 'calls', confidence: confidence != null ? confidence : null, reason: reason || '', skey: sk });
  };
  if (imp && Array.isArray(imp.edges)) {
    for (const e of imp.edges) {
      if (e && (e.kind || 'calls') === 'calls') pushEdge(e.source, e.target, 'calls', e.confidence, e.reason);
    }
  } else if (state.model) {
    for (const nid of dc.symbolNodeIds || []) {
      for (const e of (state.model.inEdges.get(nid) || [])) {
        if (e && e.kind === 'calls') pushEdge(e.source, e.target, e.kind, e.confidence, e.reason);
      }
    }
  }

  const uncheckedCalls = [];
  for (const e of rawEdges) {
    if (state.checkedMap[e.skey]) continue;
    const src = fallbackNodeRec(e.source, impNodes);
    const dst = fallbackNodeRec(e.target, impNodes);
    const cls = classifyRelation(src, dst, e, dc);
    const file = src.file || dst.file || '';
    const line = src.file ? src.line : dst.line;
    uncheckedCalls.push({
      key: e.skey,
      source: e.source, target: e.target, kind: e.kind,
      callerName: src.name || e.source, calleeName: dst.name || e.target,
      file, line,
      confidence: e.confidence != null ? e.confidence : cls.confidence,
      reason: e.reason || '',
      category: cls.category
    });
  }
  uncheckedCalls.sort((a, b) => {
    const ca = a.category === 'candidate' ? 0 : 1, cb = b.category === 'candidate' ? 0 : 1;
    return ca - cb || a.source.localeCompare(b.source) || a.target.localeCompare(b.target);
  });

  // 推荐测试：复用 isTestPath 识别 1/2 跳调用链上的测试文件符号（无 impact 时看变更符号直接上游测试）
  const testItems = [];
  const seenT = new Set();
  const collectTest = (id) => {
    if (!id || seenT.has(id)) return;
    const rec = fallbackNodeRec(id, impNodes);
    const fp = rec.file || '';
    if (!isTestPath(fp)) return;
    seenT.add(id);
    testItems.push({ id, name: rec.name || id, file: fp, line: rec.line || null });
  };
  if (imp) {
    for (const id of hop1) collectTest(id);
    for (const id of hop2) collectTest(id);
  } else if (state.model) {
    for (const nid of (dc.symbolNodeIds || [])) {
      for (const e of (state.model.inEdges.get(nid) || [])) {
        if (e && e.kind === 'calls') collectTest(e.source);
      }
    }
  }

  return {
    dc, imp, changedSymbols: dc.changedSymbols || [],
    uncheckedCalls, testItems, callEdgeTotal: rawEdges.length,
    changedIds, hop1, hop2
  };
}

function applyImpactSpotlight(bundle) {
  const nodeIds = [...bundle.changedIds, ...bundle.hop1, ...bundle.hop2];
  const changedSet = new Set(bundle.changedIds);
  const hop1Set = new Set(bundle.hop1);
  const colorById = {};
  for (const id of bundle.changedIds) colorById[id] = '#ff7a1a';      // 变更符号：亮橙
  for (const id of bundle.hop1) colorById[id] = '#ffffff';              // 1 跳直接调用方：白
  for (const id of bundle.hop2) colorById[id] = '#2dd4bf';              // 2 跳测试 / 消费方：青
  const coloredEdges = [];
  for (const e of (bundle.imp.edges || [])) {
    const c = colorById[e.source] || (hop1Set.has(e.target) || changedSet.has(e.target) ? '#e2f5ff' : null);
    coloredEdges.push(c ? Object.assign({}, e, { color: c }) : e);
  }
  const label = `提交前冲击波（变更 ${bundle.changedIds.length} · 1跳 ${bundle.hop1.length} · 2跳 ${bundle.hop2.length}）`;
  if (nodeIds.length) {
    torus.setSpotlight({ kind: 'impact', label, tone: 'amber', nodeIds, edges: coloredEdges, nodeColors: colorById });
    state.spotlight = { kind: 'impact', key: 'impact', label };
  } else {
    clearSpotlightState();
  }
}

function toggleStableCheck(skey) {
  if (!skey) return;
  const next = !state.checkedMap[skey];
  if (next) state.checkedMap[skey] = true;
  else delete state.checkedMap[skey];
  saveCheckedMap(state.checkedStorageKey, state.checkedMap);

  if (state.analysis) {
    for (const it of state.analysis.allItems) {
      if (it.stableKey === skey) {
        it.reviewed = next;
        torus.setReviewedForItem(it.key, next);
        flow.markReviewed(it.key, next);
      }
    }
    state.analysis.pendingItems = state.analysis.reviewItems.filter(i => !i.reviewed);
    state.analysis.metrics.review = state.analysis.pendingItems.length;
    state.analysis.oneLiner = computeOneLiner(state.analysis);
    renderMetricsAndBars();
  }
  renderTabsAndList();
  renderImpactPanel();
}

function impactRowHtml(name, sub, meta, extraHtml, focusId) {
  const inner = `<div class="au-item-top"><span class="au-item-name">${escapeHtml(name)}</span>${extraHtml || ''}</div>
    ${meta ? `<div class="au-item-meta">${escapeHtml(meta)}</div>` : ''}
    ${sub ? `<div class="au-item-sub">${escapeHtml(sub)}</div>` : ''}`;
  if (focusId) {
    return `<div class="au-item im-clickable" data-imp-focus="${escapeHtml(focusId)}" role="button" tabindex="0" title="点击设为当前焦点查看详情">${inner}</div>`;
  }
  return `<div class="au-item im-row">${inner}</div>`;
}

function renderImpactPanel() {
  const box = $('impactPanel');
  if (!box || state.drawerMode !== 'impact') return;
  const b = getImpactBundle();
  if (!b.dc) { box.innerHTML = ''; return; }
  const dc = b.dc;
  const loc = (f, l) => (f ? (l ? `${f}:${l}` : f) : '—');

  const chShown = b.changedSymbols.slice(0, 120);
  const chHtml = b.changedSymbols.length
    ? chShown.map(cs => impactRowHtml(cs.name, loc(cs.file, cs.line), cs.changeKindZh || '变更', '<span class="im-dot-tag it-orange">变更</span>', null)).join('')
      + (b.changedSymbols.length > chShown.length ? `<div class="au-more">共 ${b.changedSymbols.length} 条，仅列前 ${chShown.length} 条</div>` : '')
    : '<div class="au-more" style="padding:2px 6px 6px;">本次无符号级变更</div>';

  const ucShown = b.uncheckedCalls.slice(0, 150);
  const ucHtml = b.uncheckedCalls.length
    ? ucShown.map(u => {
      const confTxt = u.confidence != null ? `${Math.round(u.confidence * 100)}%` : '未知置信度';
      const tag = `<button type="button" class="crow-check impact-check-btn ${u.category === 'candidate' ? 'cand' : ''}" data-impact-check="${escapeHtml(u.key)}" title="勾选为已核对（同步核对清单与证据包，重新复制时自动移除）" aria-label="标记已核对">✓</button>`;
      const meta = `${loc(u.file, u.line)} · ${confTxt}${u.reason ? ' · ' + u.reason : ''}`;
      const sub = `调用方 ${u.callerName} → 被调方 ${u.calleeName}`;
      return `<div class="au-item im-uc-row" data-uc-key="${escapeHtml(u.key)}">
        <div class="au-item-top"><span class="au-item-name">${escapeHtml(u.callerName)} → ${escapeHtml(u.calleeName)}</span>${tag}</div>
        <div class="au-item-meta" title="${escapeHtml(meta)}">${escapeHtml(meta)}</div>
        <div class="au-item-sub">${u.category === 'candidate' ? '<span style="color:#fcd34d;">待核对启发式边 · </span>' : ''}${escapeHtml(sub)}</div>
      </div>`;
    }).join('') + (b.uncheckedCalls.length > ucShown.length ? `<div class="au-more">仅展示前 ${ucShown.length} 条，未核对共 ${b.uncheckedCalls.length} 条</div>` : '')
    : `<div class="au-more" style="padding:4px 6px;color:#6ee7b7;">${b.callEdgeTotal > 0 ? `全部 ${b.callEdgeTotal} 条冲击波调用已核对 ✓` : '2 跳内无 CALLS 入边调用'}</div>`;

  const tHtml = b.testItems.length
    ? b.testItems.slice(0, 60).map(t => impactRowHtml(t.name, loc(t.file, t.line), '', '<span class="im-dot-tag it-cyan">测试</span>', t.id)).join('')
    : '<div class="au-more" style="padding:2px 6px 6px;">2 跳调用方中未识别到测试路径符号（非测试覆盖证明）</div>';

  box.innerHTML = `
    <div class="au-topbar">
      <span class="au-scope">${b.imp ? '全量 CALLS 2 跳冲击波' : 'CLI 审查（无全量冲击波索引）'}</span>
      <span class="au-top-ops">${state.spotlight && state.spotlight.kind === 'impact' ? '<button type="button" class="au-link" id="impactClearSpot">退出聚光</button>' : '<button type="button" class="au-link" id="impactReapplySpot">重聚光</button>'}</span>
    </div>
    <div class="au-group">
      <div class="au-group-head"><span class="au-group-title"><i class="au-dot amber"></i>变更符号<span class="au-cnt">${b.changedSymbols.length}</span></span><span class="au-group-tag">${b.changedIds.length} 个已映射星点</span></div>
      ${chHtml}
    </div>
    <div class="au-group">
      <div class="au-group-head"><span class="au-group-title"><i class="au-dot blue"></i>未核对调用<span class="au-cnt" data-im-uc-count="${b.uncheckedCalls.length}">${b.uncheckedCalls.length}</span></span><span class="au-group-tag">共 ${b.callEdgeTotal} 条 · 点 ✓ 核对</span></div>
      ${ucHtml}
    </div>
    <div class="au-group">
      <div class="au-group-head"><span class="au-group-title"><i class="au-dot cyan"></i>推荐测试<span class="au-cnt">${b.testItems.length}</span></span><span class="au-group-tag">isTestPath</span></div>
      ${tHtml}
    </div>`;
}

function buildEvidenceMarkdown() {
  const dc = state.detectChanges;
  if (!dc || !state.model) return '';
  const b = getImpactBundle();
  const rootAbs = (dc.raw && dc.raw.root) || (state.model.meta && state.model.meta.root) || '';
  const cleanTxt = (s) => {
    let t = String(s == null ? '' : s).replace(/\s+/g, ' ').trim();
    if (rootAbs && rootAbs.length > 3) t = t.split(rootAbs).join('<root>');
    return t;
  };
  const loc = (f, l) => {
    let fp = String(f || '').replace(/\\/g, '/');
    if (rootAbs && rootAbs.length > 3) fp = fp.split(String(rootAbs).replace(/\\/g, '/')).join('');
    fp = fp.replace(/^\/+/, '');
    return fp ? (l ? `${fp}:${l}` : fp) : '外部符号';
  };
  const fmtGroup = (title, items, fmt) => {
    const head = items.length > 10 ? `${title}（共 ${items.length} 条，仅列前 10）` : title;
    const lines = items.slice(0, 10).map(it => cleanTxt(fmt(it)));
    return [`### ${head}`, ...(lines.length ? lines : ['- （无）'])].join('\n');
  };

  const scope = (dc.raw && (dc.raw.scope || dc.raw.diffMode)) || 'all';
  const snapTime = (state.model.meta && (state.model.meta.createdAt || state.model.meta.generatedAt)) || (dc.raw && dc.raw.generatedAt) || '—';
  const project = (state.model.meta && state.model.meta.rootLabel) || '当前项目';
  const head = [
    '## CodeLattice 提交前审查',
    `- 项目：${cleanTxt(project)} · 快照时间：${cleanTxt(snapTime)} · scope：${cleanTxt(scope)} · Git 风险：${cleanTxt(dc.riskLabel || dc.risk || '未知')}`
  ].join('\n');

  const chSection = fmtGroup('变更符号', b.changedSymbols, cs =>
    `- ${cs.name} · ${loc(cs.file, cs.line)} · ${cs.changeKindZh || '变更'}`);
  const ucSection = fmtGroup('未核对调用', b.uncheckedCalls, u =>
    `- ${u.callerName} → ${u.calleeName} · ${loc(u.file, u.line)} · ${u.confidence != null ? Math.round(u.confidence * 100) + '%' : '未知置信度'} · ${u.reason || 'calls'}`);
  const tSection = fmtGroup('推荐测试', b.testItems, t =>
    `- ${t.name} · ${loc(t.file, t.line)}`);
  const followItems = [...new Set([...(dc.reviewChecklist || []), ...(dc.recommendedFollowups || [])].map(String))];
  const fSection = fmtGroup('CLI 复核建议', followItems, s => `- ${s}`);
  const limitSection = [
    '### 静态分析限制',
    '- 调用关系来自静态启发式分析，非编译器、运行时或测试覆盖率证明；请结合源码审查与实际测试确认后再提交。'
  ].join('\n');

  let md = [head, chSection, ucSection, tSection, fSection, limitSection].join('\n\n');
  if (rootAbs && rootAbs.length > 3) md = md.split(rootAbs).join('<root>');
  return md;
}

async function copyEvidencePackage() {
  const md = buildEvidenceMarkdown();
  if (!md) {
    showToast('请先运行「查本地改动」生成审查数据', 'warn');
    return false;
  }
  const okCopy = await copyTextToClipboard(md);
  showToast(
    okCopy ? '已复制提交前证据包 Markdown（已排除已核对项），可直接粘贴给 AI' : '复制失败：浏览器未授予剪贴板权限',
    okCopy ? '' : 'warn'
  );
  return okCopy;
}

/* ==================== 真实 detect-changes ==================== */
async function runDetectChanges() {
  if (state.dcRunning) return;
  if (!state.model) {
    showToast('请先选择并加载一个项目快照', 'warn');
    openProjectPopover();
    return;
  }
  const modelAtStart = state.model;
  const root = state.model.meta.root;
  const language = state.model.meta.language || 'auto';
  if (!root || String(root).startsWith('<')) {
    showToast('该快照根路径已脱敏或缺失，无法定位本地 Git 目录', 'warn');
    return;
  }

  const sid = state.currentSnapshotId || (state.model.meta && state.model.meta.id);
  const snapshotId = (sid && !String(sid).startsWith('local:')) ? String(sid) : undefined;

  state.dcRunning = true;
  const seq = ++state.dcSeq;
  const btn = $('btnDetectChanges');
  btn.disabled = true;
  btn.textContent = '检查中…';

  try {
    const dcRaw = await api.detectChanges({ root, language, scope: 'all', snapshotId });
    // 快照已切换或已有更新一轮检查：迟到响应绝不覆盖当前画面
    if (state.model !== modelAtStart || seq !== state.dcSeq) return;

    // 先把全量 impact 节点登记进内存 model，保证 3,200 主图外真实节点可建实体星、参与星环与列表渲染
    if (dcRaw && dcRaw.impact && Array.isArray(dcRaw.impact.nodes)) {
      for (const n of dcRaw.impact.nodes) {
        if (n && n.id) ensureRemoteNodeRegistered(state.model, n, n.id);
      }
    }
    const dc = applyDetectChanges(dcRaw, modelAtStart);
    state.detectChanges = dc;

    // 重新计算星点静态抽样优先级，让 Git 变更符号优先进入星环亮星池（位置仍由节点 id 确定性决定）
    torus.setData(state.model, buildStarPlan(state.model, dc));

    const hasChanges = dc.changedFileCount > 0 || dc.changedSymbolCount > 0 || dc.changedFiles.length > 0;
    let nextFocalId = state.analysis ? state.analysis.focal.id : state.model.defaultFocalId;
    if (dc.symbolNodeIds.length) {
      const curChanged = nextFocalId && dc.isNodeChanged(state.model.nodesById.get(nextFocalId));
      if (!curChanged) nextFocalId = dc.symbolNodeIds[0];
    }

    // 先恢复普通焦点展示（保留随后要设置的冲击波聚光），再按命中/干净分支设置抽屉与聚光
    if (nextFocalId) focusTarget(nextFocalId, { keepFilter: false, keepSpotlight: true });
    buildQuickList();

    if (hasChanges) {
      btn.classList.add('has-git');
      setView(0);
      setDrawerOpen(true, { silent: true });
      if (dc.impact) {
        state.drawerMode = 'impact';
        syncDrawerModeUi();
        const b = getImpactBundle();
        applyImpactSpotlight(b);
        renderImpactPanel();
        showToast(`提交前冲击波：${b.changedIds.length} 个变更符号 · 1 跳 ${b.hop1.length} · 2 跳 ${b.hop2.length} · Git ${dc.riskLabel}`);
      } else {
        state.drawerMode = 'symbol';
        clearSpotlightState();
        syncDrawerModeUi();
        showToast(`Git 改动风险：${dc.riskLabel} · ${dc.changedFileCount} 个改动文件（缺少全量索引，未叠加 2 跳冲击波）`, 'warn');
      }
      if (!dc.symbolNodeIds.length) {
        showToast(`检测到 ${dc.changedFileCount} 个文件改动（未映射到本地符号）· 风险 ${dc.riskLabel}`, 'warn');
      }
    } else {
      btn.classList.remove('has-git');
      state.drawerMode = 'symbol';
      clearSpotlightState();
      renderRightPanel();
      renderFilterUi();
      syncDrawerModeUi();
      showToast('当前目录没有未提交的 Git 改动，已恢复正常星环');
    }
    renderGitBlocks();
    renderTabsAndList();
    updateDrawerToggleBadge();
  } catch (err) {
    if (state.model !== modelAtStart || seq !== state.dcSeq) return;
    const msg = (err && err.message) || '未知错误';
    const hint = (err && err.hint) || '';
    const combined = `${msg} ${hint}`;
    if (/not[_ ]a[_ ]git|不是.{0,6}git|非.{0,4}git仓库|requires a git|git repository|exit code 128/i.test(combined)) {
      showToast('该目录不是 Git 仓库', 'warn');
    } else if (err && err.offline) {
      showToast('后端未连接，无法运行 detect-changes（可直接拖入本地快照 JSON 浏览）', 'warn');
      updateServerStatusUi(false);
    } else {
      showToast(`检查本地改动失败：${msg}`, 'err');
    }
  } finally {
    if (seq === state.dcSeq) {
      state.dcRunning = false;
      btn.disabled = false;
      btn.textContent = '查本地改动';
    }
  }
}

/* ==================== 快照库与项目/快照浮层 ==================== */
function updateServerStatusUi(online) {
  state.serverOnline = !!online;
  const st = $('ppServerStatus');
  if (online) {
    st.textContent = '服务已连接';
    st.className = 'pp-status ok';
  } else {
    st.textContent = '后端离线 · 本地模式';
    st.className = 'pp-status off';
  }
  $('backendBadge').style.display = online ? 'none' : 'inline-block';
  if (!online) $('repoDot').classList.add('offline');
  else $('repoDot').classList.remove('offline');
}

async function refreshSnapshots() {
  if (location.protocol === 'file:') {
    updateServerStatusUi(false);
    renderSnapshotList();
    return [];
  }
  try {
    const list = await api.listSnapshots();
    state.snapshots = Array.isArray(list) ? list : [];
    updateServerStatusUi(true);
  } catch (err) {
    if (err instanceof ApiError && err.offline) updateServerStatusUi(false);
    state.snapshots = [];
  }
  renderSnapshotList();
  return state.snapshots;
}

function renderSnapshotList() {
  const box = $('snapshotList');
  const list = state.snapshots || [];
  if (!list.length) {
    box.innerHTML = `<div class="cl-empty" style="padding:10px 6px;">${state.serverOnline ? '快照库暂无已保存快照，可在上方输入路径开始分析。' : '后端未连接或快照库为空；可在下方加载本地 JSON 离线查看。'}</div>`;
    return;
  }
  box.innerHTML = list.slice(0, 60).map(s => {
    const sum = s.summary || {};
    const symCnt = typeof sum.symbolCount === 'number' ? sum.symbolCount : null;
    const edgeCnt = typeof sum.edgeCount === 'number' ? sum.edgeCount : null;
    const active = state.loaded && s.id === state.currentSnapshotId;
    const langs = Array.isArray(s.languages) && s.languages.length > 1 ? s.languages.join('+') : (s.language || 'auto');
    const metaLeft = (symCnt != null ? `${symCnt} 符号` : '快照') + (edgeCnt != null ? ` · ${edgeCnt} 边` : '');
    return `<button type="button" class="snap-item ${active ? 'active' : ''}" data-snapid="${escapeHtml(s.id)}" title="${escapeHtml((s.root || '') + '\n' + (s.createdAt || ''))}">
      <div class="si-top"><span class="si-name">${escapeHtml(s.rootLabel || s.id)}</span><span class="si-lang">${escapeHtml(langs)}${s.workspaceMode ? ' · 工作区' : ''}</span></div>
      <div class="si-meta"><span>${escapeHtml(metaLeft)}</span><span>${escapeHtml(fmtTime(s.createdAt))}</span></div>
    </button>`;
  }).join('');

  box.querySelectorAll('[data-snapid]').forEach(btn => {
    btn.addEventListener('click', async (e) => {
      e.stopPropagation();
      const id = btn.dataset.snapid;
      closeProjectPopover();
      const ok = await loadSnapshotById(id);
      if (ok) showToast(`已切换快照：${state.model ? state.model.meta.rootLabel : id}`);
    });
  });
}

function openProjectPopover() {
  $('projectPopover').classList.add('open');
  $('repoChip').setAttribute('aria-expanded', 'true');
  if (state.serverOnline) refreshSnapshots();
  else {
    // 乐观探测一次，用户启动服务后重新打开浮层可自动连上
    refreshSnapshots();
  }
}
function closeProjectPopover() {
  $('projectPopover').classList.remove('open');
  $('repoChip').setAttribute('aria-expanded', 'false');
}

function setWorkspaceMode(on) {
  state.workspaceMode = !!on;
  $('btnModeSingle').classList.toggle('active', !state.workspaceMode);
  $('btnModeWs').classList.toggle('active', state.workspaceMode);
  if (state.workspaceMode) $('analyzeLangSelect').value = 'auto';
}

async function pickDirectoryFlow() {
  if (!state.serverOnline) {
    // 离线时引导到目录浏览或手动输入
    showToast('后端未连接：请手动粘贴目录绝对路径，或启动观测舱服务后使用原生选择器', 'warn');
    $('analyzePathInput').focus();
    return;
  }
  try {
    const path = await api.pickDirectory();
    if (path) {
      $('analyzePathInput').value = path;
      showToast(`已选择目录：${path}`);
      // 自动探测目录语言提示（不强制覆盖用户选择）
      try {
        const fs = await api.fsList(path);
        const detected = fs && (fs.language || fs.detectedLanguage);
        if (detected && DEFAULT_LANGS.includes(detected)) $('analyzeLangSelect').value = detected;
      } catch (e) { /* 语言自动识别失败不影响手选 */ }
    } else {
      showToast('未选择目录（已取消）');
    }
  } catch (err) {
    const msg = (err && err.message) || '';
    if (/cancel|取消|-128|User canceled/i.test(msg)) {
      // 系统原生取消不报错，转用内置目录浏览方便继续
      openFsBrowser();
      return;
    }
    showToast(`原生选择器不可用，已切换目录浏览：${msg}`, 'warn');
    openFsBrowser();
  }
}

function normalizeFsEntries(data) {
  if (!data || typeof data !== 'object') return { current: '', parent: '', language: '', dirs: [] };
  const current = data.path || data.current || data.dir || '';
  const parent = data.parent || '';
  const language = data.language || data.detectedLanguage || '';
  const rawArr = Array.isArray(data.dirs) ? data.dirs
    : (Array.isArray(data.entries) ? data.entries
      : (Array.isArray(data.subdirectories) ? data.subdirectories : (Array.isArray(data.items) ? data.items : (Array.isArray(data) ? data : []))));
  const dirs = [];
  for (const item of rawArr) {
    if (typeof item === 'string') {
      dirs.push({ name: item.split('/').filter(Boolean).pop() || item, path: item, language: '' });
    } else if (item && typeof item === 'object') {
      if (item.type === 'file' || item.isFile) continue;
      const p = item.path || item.fullPath || item.dir || '';
      const n = item.name || item.label || String(p).split('/').filter(Boolean).pop() || p;
      if (p || n) dirs.push({ name: n, path: p || n, language: item.language || item.lang || '' });
    }
  }
  return { current, parent, language, dirs };
}

async function openFsBrowser(customPath) {
  if (!state.serverOnline) {
    showToast('目录浏览需要连接观测舱后端服务（当前离线）', 'warn');
    return;
  }
  $('fsBrowser').style.display = 'block';
  await loadFsDir(customPath != null ? customPath : ($('analyzePathInput').value.trim() || ''));
}

async function loadFsDir(path) {
  $('fsCurrentPath').textContent = path || '默认目录…';
  try {
    const data = await api.fsList(path);
    const info = normalizeFsEntries(data);
    state.fsPath = info.current || path;
    state.fsParent = info.parent || '';
    $('fsCurrentPath').textContent = state.fsPath || '(根)';
    $('fsCurrentPath').title = state.fsPath;
    if (info.language && DEFAULT_LANGS.includes(info.language)) $('analyzeLangSelect').value = info.language;
    if (!info.dirs.length) {
      $('fsList').innerHTML = '<div class="cl-empty" style="padding:8px;">该目录下没有可进入的子目录</div>';
      return;
    }
    $('fsList').innerHTML = info.dirs.map(d => `<button type="button" class="fs-item" data-fspath="${escapeHtml(d.path)}"><span style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap;">📁 ${escapeHtml(d.name)}</span>${d.language ? `<span class="fs-lang">${escapeHtml(d.language)}</span>` : ''}</button>`).join('');
    $('fsList').querySelectorAll('[data-fspath]').forEach(el => {
      el.addEventListener('click', () => loadFsDir(el.dataset.fspath));
      el.addEventListener('dblclick', () => useFsCurrentDir(el.dataset.fspath));
    });
  } catch (err) {
    $('fsList').innerHTML = `<div class="cl-empty" style="padding:8px;">目录读取失败：${escapeHtml(err.message)}</div>`;
  }
}

function useFsCurrentDir(customPath) {
  const p = customPath || state.fsPath;
  if (!p) return;
  $('analyzePathInput').value = p;
  $('fsBrowser').style.display = 'none';
  showToast(`已填入分析路径：${p}`);
}

function renderJobProgress(job) {
  const box = $('analysisProgress');
  box.style.display = 'block';
  const st = $('apStatusText');
  const fill = $('apProgressFill');
  const meta = $('apProgressMeta');
  const cancelBtn = $('btnCancelJob');

  if (!job || job.status === 'running' || job.status === 'queued' || job.status === 'pending') {
    st.textContent = `正在分析 ${(state.analysisJob && state.analysisJob.rootLabel) || '目标项目'}…`;
    st.className = 'ap-status';
    fill.className = 'ap-fill indet';
    fill.style.width = '';
    const sec = job && typeof job.elapsedMs === 'number' ? (job.elapsedMs / 1000).toFixed(1) + 's' : '…';
    const lastLine = (job && job.progress) ? String(job.progress).split('\n').pop().trim() : '子进程静态分析运行中';
    meta.textContent = `${sec} · ${lastLine}`;
    meta.title = lastLine;
    meta.style.whiteSpace = 'nowrap';
    cancelBtn.style.display = 'inline-block';
    $('btnStartAnalyze').disabled = true;
  } else if (job.status === 'completed') {
    st.textContent = '分析完成';
    st.className = 'ap-status ok';
    fill.className = 'ap-fill ok';
    meta.textContent = `耗时 ${job.elapsedMs != null ? (job.elapsedMs / 1000).toFixed(1) + 's' : '—'} · 快照已生成`;
    meta.style.whiteSpace = 'nowrap';
    cancelBtn.style.display = 'none';
    $('btnStartAnalyze').disabled = false;
  } else if (job.status === 'cancelled') {
    st.textContent = '已取消分析';
    st.className = 'ap-status';
    fill.className = 'ap-fill';
    fill.style.width = '0%';
    meta.textContent = '子进程已终止，未写入残缺快照';
    cancelBtn.style.display = 'none';
    $('btnStartAnalyze').disabled = false;
  } else {
    st.textContent = '分析失败';
    st.className = 'ap-status err';
    fill.className = 'ap-fill err';
    meta.textContent = job.error || '分析子进程返回错误';
    meta.title = job.error || '';
    meta.style.whiteSpace = 'normal';
    meta.style.maxHeight = '68px';
    meta.style.overflowY = 'auto';
    cancelBtn.style.display = 'none';
    $('btnStartAnalyze').disabled = false;
  }
}

async function startAnalyzeFlow() {
  const rootInput = $('analyzePathInput').value.trim();
  if (!rootInput) {
    showToast('请先填写或选择要分析的项目目录路径', 'warn');
    $('analyzePathInput').focus();
    return;
  }
  if (state.analysisJob && state.analysisJob.status === 'running') {
    showToast('已有分析任务正在运行，可先点击取消或等待完成', 'warn');
    return;
  }
  if (!state.serverOnline) {
    updateServerStatusUi(true); // 乐观尝试一次，若真离线会在 catch 中恢复
  }

  const language = state.workspaceMode ? 'auto' : ($('analyzeLangSelect').value || 'auto');
  const workspace = state.workspaceMode;
  state.analysisJob = { jobId: '', status: 'starting', rootLabel: rootInput.replace(/\/+$/, '').split('/').pop() || rootInput };
  renderJobProgress({ status: 'running', elapsedMs: 0, progress: '正在提交分析任务…' });
  $('btnCancelJob').style.display = 'none';

  if (state.jobPollController) state.jobPollController.abort();
  const ctrl = new AbortController();
  state.jobPollController = ctrl;

  try {
    let jobStart;
    try {
      jobStart = await api.analyze({ root: rootInput, language, workspace, redactRoot: false });
    } catch (err) {
      // 409 并发冲突：提示用户并复用已存在的运行任务继续轮询
      if (err instanceof ApiError && err.status === 409) {
        const existingJobId = (err.data && err.data.jobId) || (state.analysisJob && state.analysisJob.jobId);
        showToast('已有分析任务正在运行（同一时间仅允许一个分析任务）', 'warn');
        if (!existingJobId) throw err;
        jobStart = { jobId: existingJobId };
      } else throw err;
    }

    if (!jobStart || !jobStart.jobId) {
      // 若服务端同步完成并直接返回 snapshotId
      if (jobStart && jobStart.snapshotId) {
        await onJobCompleted({ status: 'completed', snapshotId: jobStart.snapshotId, elapsedMs: 0 });
        return;
      }
      throw new Error('服务端未返回有效的 jobId');
    }

    state.analysisJob = {
      jobId: jobStart.jobId,
      status: 'running',
      rootLabel: jobStart.rootLabel || state.analysisJob.rootLabel
    };
    updateServerStatusUi(true);
    renderJobProgress({ status: 'running', elapsedMs: 0, progress: '任务已启动，正在解析源码…' });
    $('btnCancelJob').style.display = 'inline-block';

    const finalJob = await api.pollJob(jobStart.jobId, {
      signal: ctrl.signal,
      intervalMs: 900,
      onProgress: (job) => {
        if (job && job.status === 'running') renderJobProgress(job);
      }
    });

    if (finalJob.status === 'completed') {
      await onJobCompleted(finalJob);
    } else {
      state.analysisJob = null;
      renderJobProgress(finalJob);
      if (finalJob.status === 'failed') showToast(`分析失败：${finalJob.error || '子进程异常退出'}`, 'err');
    }
  } catch (err) {
    if (err && err.code === 'aborted') return; // 本地取消轮询，静默处理
    state.analysisJob = null;
    if (err && err.offline) updateServerStatusUi(false);
    renderJobProgress({ status: 'failed', error: (err && err.message) || '分析请求失败', elapsedMs: 0 });
    showToast(`无法开始分析：${(err && err.message) || '未知错误'}`, 'err');
  }
}

async function onJobCompleted(job) {
  renderJobProgress(job);
  await refreshSnapshots();
  const sid = job.snapshotId || (state.snapshots[0] && state.snapshots[0].id);
  if (!sid) {
    showToast('分析完成但未找到生成的快照文件', 'warn');
    return;
  }
  closeProjectPopover();
  const ok = await loadSnapshotById(sid);
  if (ok) showToast(`分析完成，已加载「${state.model.meta.rootLabel}」快照`);
  state.analysisJob = null;
}

async function cancelAnalyzeJob() {
  const j = state.analysisJob;
  if (state.jobPollController) state.jobPollController.abort();
  if (j && j.jobId) {
    try {
      await api.cancelJob(j.jobId);
      showToast('已发送取消信号，分析子进程终止中');
    } catch (err) {
      showToast(`取消任务请求失败：${err.message}`, 'warn');
    }
  }
  state.analysisJob = null;
  renderJobProgress({ status: 'cancelled' });
}

/* ==================== 本地 JSON 文件与拖拽 ==================== */
async function handleLocalFile(file) {
  if (!file) return;
  try {
    const { payload, meta } = await readLocalSnapshotFile(file);
    meta.isLocalFile = true;
    const ok = loadSnapshotObject(payload, meta);
    if (ok) {
      closeProjectPopover();
      showToast(`已加载本地快照：${meta.rootLabel}（${state.model.summary.symbolCount} 符号）`);
    }
  } catch (err) {
    showToast(err.message || '本地 JSON 解析失败', 'err');
  }
}

function triggerLocalJsonPicker() {
  const inp = $('localJsonInput');
  inp.value = '';
  inp.click();
}

function bindDragAndDrop() {
  let dragDepth = 0;
  const hasFiles = (e) => !!(e.dataTransfer && e.dataTransfer.types && Array.prototype.includes.call(e.dataTransfer.types, 'Files'));
  window.addEventListener('dragenter', (e) => {
    if (!hasFiles(e)) return;
    e.preventDefault();
    dragDepth++;
    $('dropOverlay').classList.add('show');
  });
  window.addEventListener('dragover', (e) => {
    if (!hasFiles(e)) return;
    e.preventDefault();
    try { e.dataTransfer.dropEffect = 'copy'; } catch (err) {}
  });
  window.addEventListener('dragleave', (e) => {
    if (!hasFiles(e)) return;
    dragDepth = Math.max(0, dragDepth - 1);
    if (dragDepth === 0) $('dropOverlay').classList.remove('show');
  });
  window.addEventListener('drop', (e) => {
    e.preventDefault();
    dragDepth = 0;
    $('dropOverlay').classList.remove('show');
    const files = e.dataTransfer ? e.dataTransfer.files : null;
    if (files && files.length) handleLocalFile(files[0]);
  });
}

/* ==================== 搜索（/ 聚焦，全量真实符号与文件） ==================== */
function computeSearchMatches(rawQuery) {
  const q = String(rawQuery || '').trim().toLowerCase();
  if (!q || !state.model) return [];
  const scored = [];
  const catalog = state.model.searchCatalog;
  const focalSec = state.analysis ? state.analysis.sectorIndex : -1;

  for (let i = 0; i < catalog.length; i++) {
    const item = catalog[i];
    let score = -1;
    if (item.nameLc === q || item.subLc === q) score = 110;
    else if (item.nameLc.startsWith(q)) score = 78;
    else if (item.nameLc.indexOf(q) >= 0) score = 54;
    else if (item.fileLc.indexOf(q) >= 0 || item.subLc.indexOf(q) >= 0) score = 28;
    if (score >= 0) {
      const bonus = (item.sectorIndex === focalSec ? 5 : 0) + (item.inGraph ? 3 : 0);
      scored.push({ item, score: score + bonus });
    }
  }
  scored.sort((a, b) => b.score - a.score || a.item.name.length - b.item.name.length);
  const out = [];
  const seen = new Set();
  for (const s of scored) {
    const dedupKey = `${s.item.type}:${s.item.name}|${s.item.file || ''}`;
    if (seen.has(dedupKey)) continue;
    seen.add(dedupKey);
    out.push(s.item);
    if (out.length >= 12) break;
  }
  return out;
}

function renderSearchDrop(query, opts = {}) {
  const drop = $('searchDrop');
  const ms = state.searchMatches;
  if (!state.model) {
    drop.innerHTML = '<div class="sd-empty">请先加载项目快照，再搜索全部真实符号与文件。</div>';
    drop.classList.add('open');
    return;
  }
  const totalScope = Math.max(state.model.searchCatalog.length, state.searchRemoteTotal || 0, state.model.meta?.symbolCount || 0);
  if (!ms.length) {
    const statusHint = opts.loading ? '正在检索全仓索引…' : `没有找到匹配「${escapeHtml(query)}」的符号或文件路径，试试函数名片段、模块名或目录前缀。`;
    drop.innerHTML = `<div class="sd-head">搜索全部 ${totalScope} 个真实符号与文件</div><div class="sd-empty">${statusHint}</div>`;
    drop.classList.add('open');
    return;
  }
  const kindTag = (m) => m.type === 'file' ? '文件' : (m.kindLabel || '符号');
  const scopeLabel = state.searchRemoteTotal > state.model.searchCatalog.length
    ? `全仓索引（${state.searchRemoteTotal} 项）`
    : '全量搜索';
  let html = `<div class="sd-head">${scopeLabel} · 命中前 ${ms.length} 项 · ↑↓ 选择，回车聚焦</div>`;
  ms.forEach((m, i) => {
    const loc = m.file ? (m.line ? `${m.file}:${m.line}` : m.file) : '外部符号';
    const srcTag = m.inGraph ? '' : (m.fromSidecar ? ' · 全仓索引' : ' · explore');
    html += `<button type="button" class="sd-item ${i === state.searchSel ? 'sel' : ''}" data-sidx="${i}" title="${escapeHtml(m.name)} · ${escapeHtml(loc)}">
      <div class="sd-sym">${escapeHtml(m.name.length > 44 ? m.name.slice(0, 44) + '…' : m.name)}</div>
      <div class="sd-meta"><span>${escapeHtml(kindTag(m))}${srcTag}</span><span class="sd-file">${escapeHtml(loc)}</span></div>
    </button>`;
  });
  drop.innerHTML = html;
  drop.classList.add('open');
  drop.querySelectorAll('.sd-item').forEach(el => {
    el.addEventListener('mousedown', (e) => {
      e.preventDefault();
      chooseSearchResult(parseInt(el.dataset.sidx, 10) || 0);
    });
  });
}

function mergeSearchHits(localHits, remoteItems) {
  const out = [];
  const seen = new Set();
  const pushOne = (it) => {
    const k = `${it.type}:${it.name}|${it.file || ''}|${it.line || 0}`;
    if (seen.has(k)) return;
    seen.add(k);
    out.push(it);
  };
  for (const h of localHits) pushOne(h);
  for (const r of (remoteItems || [])) {
    if (!r || !r.id) continue;
    pushOne({
      id: r.id,
      type: r.type === 'file' ? 'file' : 'symbol',
      name: r.name || r.id,
      file: r.file || '',
      line: r.line || 0,
      kindLabel: r.type === 'file' ? '文件' : '符号',
      inGraph: !!(state.model && state.model.nodesById.has(r.id)),
      fromSidecar: true
    });
    if (out.length >= 16) break;
  }
  return out.slice(0, 16);
}

function runSearch(q) {
  const query = String(q || '').trim();
  clearTimeout(state.searchTimer);
  if (state.searchAbort) { try { state.searchAbort.abort(); } catch (e) {} state.searchAbort = null; }
  if (!query) {
    state.searchMatches = [];
    $('searchDrop').classList.remove('open');
    return;
  }
  const localHits = computeSearchMatches(query);
  state.searchMatches = localHits;
  state.searchSel = 0;

  const sid = state.currentSnapshotId || (state.model?.meta?.id);
  const canRemote = !!(state.serverOnline && sid && !String(sid).startsWith('local:'));
  renderSearchDrop(query, { loading: canRemote && !localHits.length });

  if (!canRemote) return;
  const seq = ++state.searchReqSeq;
  state.searchTimer = setTimeout(async () => {
    const ctrl = new AbortController();
    state.searchAbort = ctrl;
    const data = await api.searchSnapshot(sid, query, { limit: 20, signal: ctrl.signal });
    if (ctrl.signal.aborted || seq !== state.searchReqSeq || $('searchInput').value.trim() !== query) return;
    if (data && Array.isArray(data.items)) {
      if (typeof data.totalIndexed === 'number' && data.totalIndexed > 0) {
        state.searchRemoteTotal = data.totalIndexed;
      }
      state.searchMatches = mergeSearchHits(localHits, data.items);
      state.searchSel = Math.min(state.searchSel, Math.max(0, state.searchMatches.length - 1));
      renderSearchDrop(query, { loading: false });
    } else if (!localHits.length) {
      renderSearchDrop(query, { loading: false });
    }
  }, 110);
}

function chooseSearchResult(i) {
  const m = state.searchMatches[i];
  if (!m) return;
  // B1 终点选择拦截：必须在原有 setView(0) 之前处理，保留起点 A 不覆盖焦点
  if (state.pathFromId) {
    const fromId = state.pathFromId;
    exitPathTargetPick();
    $('searchDrop').classList.remove('open');
    $('searchInput').value = '';
    $('searchInput').blur();
    tracePathBetween(fromId, m.id);
    return;
  }
  $('searchDrop').classList.remove('open');
  $('searchInput').value = '';
  $('searchInput').blur();
  if (state.view !== 0) setView(0);

  // 若该符号/文件来自服务端全仓 sidecar 检索、尚未注册进 3,200 主图节点表，先登记再聚焦并自动拉取 /neighbors
  if (state.model && m.id && !state.model.nodesById.has(m.id)) {
    ensureRemoteNodeRegistered(state.model, {
      id: m.id,
      label: m.name,
      file: m.file || '',
      line: m.line || 0,
      kind: m.type === 'file' ? 'file' : 'symbol'
    }, m.id);
  }

  if (m.type === 'file') {
    focusTarget({ id: m.id, kind: 'file', file: m.file });
    showToast(`已聚焦真实文件：${m.file}`);
  } else {
    focusTarget(m.id);
    showToast(`已聚焦：${m.name}`);
  }
}

function bindSearch() {
  const inp = $('searchInput');
  inp.addEventListener('input', () => runSearch(inp.value));
  inp.addEventListener('focus', () => { if (inp.value.trim()) runSearch(inp.value); });
  inp.addEventListener('blur', () => { setTimeout(() => $('searchDrop').classList.remove('open'), 140); });
  inp.addEventListener('keydown', (e) => {
    const n = state.searchMatches.length;
    if (e.key === 'ArrowDown' && n) {
      e.preventDefault();
      state.searchSel = (state.searchSel + 1) % n;
      renderSearchDrop(inp.value);
    } else if (e.key === 'ArrowUp' && n) {
      e.preventDefault();
      state.searchSel = (state.searchSel - 1 + n) % n;
      renderSearchDrop(inp.value);
    } else if (e.key === 'Enter') {
      e.preventDefault();
      if (n) chooseSearchResult(state.searchSel);
    } else if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      exitPathTargetPick();
      $('searchDrop').classList.remove('open');
      inp.blur();
    }
  });
}

/* ==================== 全局事件绑定 ==================== */
function bindEvents() {
  $('btnViewTorus').addEventListener('click', () => setView(0));
  $('btnViewFlow').addEventListener('click', () => setView(1));
  const auditNavBtn = $('btnViewAudit');
  if (auditNavBtn) {
    auditNavBtn.addEventListener('click', () => {
      if (state.drawerOpen && state.drawerMode === 'audit') {
        setDrawerOpen(false);
        return;
      }
      if (state.view !== 0) setView(0);
      runAudit();
    });
  }
  const quickTraceBtn = $('btnQuickTracePath');
  if (quickTraceBtn) {
    quickTraceBtn.addEventListener('click', (e) => {
      e.stopPropagation();
      if (!state.analysis) return;
      runTraceFromCurrent();
    });
  }
  const quickPickBtn = $('btnQuickPickTarget');
  if (quickPickBtn) {
    quickPickBtn.addEventListener('click', (e) => {
      e.stopPropagation();
      if (!state.analysis) return;
      startPathTargetPick();
    });
  }
  $('btnOpenFlow').addEventListener('click', () => {
    if (!state.model) return;
    setView(1);
  });
  $('btnToggleDrawer').addEventListener('click', () => {
    if (state.drawerOpen && state.drawerMode !== 'symbol') {
      state.drawerMode = 'symbol';
      syncDrawerModeUi();
      return;
    }
    if (!state.drawerOpen) {
      state.drawerMode = 'symbol';
      syncDrawerModeUi();
    }
    setDrawerOpen(!state.drawerOpen);
  });
  $('btnCloseDrawer').addEventListener('click', () => setDrawerOpen(false));
  $('btnOpenDetail').addEventListener('click', (e) => {
    e.stopPropagation();
    state.drawerMode = 'symbol';
    syncDrawerModeUi();
    setDrawerOpen(true);
  });
  $('btnViewFocalSource').addEventListener('click', (e) => {
    e.stopPropagation();
    toggleFocalSource();
  });
  $('flyinPill').addEventListener('click', (e) => {
    e.stopPropagation();
    exitFlyIn();
  });
  $('btnResetView').addEventListener('click', () => {
    torus.resetView();
    showToast('视角已重置回全景当前焦点');
  });
  $('btnAutoSpin').addEventListener('click', () => {
    const next = !torus.getAutoSpin();
    torus.setAutoSpin(next);
    $('btnAutoSpin').textContent = next ? '缓转: 开' : '缓转: 关';
    showToast(next ? '已开启星环自动缓慢旋转' : '已关闭自动旋转，可手动拖拽查看');
  });

  // 项目与快照浮层
  $('repoChip').addEventListener('click', (e) => {
    e.stopPropagation();
    if ($('projectPopover').classList.contains('open')) closeProjectPopover();
    else openProjectPopover();
  });
  $('btnPickDir').addEventListener('click', pickDirectoryFlow);
  $('btnBrowseFallback').addEventListener('click', () => {
    if ($('fsBrowser').style.display === 'none') openFsBrowser();
    else $('fsBrowser').style.display = 'none';
  });
  $('btnFsUp').addEventListener('click', () => {
    if (state.fsParent) loadFsDir(state.fsParent);
    else if (state.fsPath) {
      const parts = state.fsPath.replace(/\/+$/, '').split('/');
      parts.pop();
      loadFsDir(parts.join('/') || '/');
    } else loadFsDir('');
  });
  $('btnFsUse').addEventListener('click', () => useFsCurrentDir());
  $('btnModeSingle').addEventListener('click', () => setWorkspaceMode(false));
  $('btnModeWs').addEventListener('click', () => setWorkspaceMode(true));
  $('btnStartAnalyze').addEventListener('click', startAnalyzeFlow);
  $('btnCancelJob').addEventListener('click', cancelAnalyzeJob);
  $('btnRefreshSnapshots').addEventListener('click', async () => {
    await refreshSnapshots();
    showToast(state.serverOnline ? `快照库已刷新（${state.snapshots.length} 个可用快照）` : '后端未连接，快照库刷新失败', state.serverOnline ? '' : 'warn');
  });
  $('btnLoadLocalJson').addEventListener('click', triggerLocalJsonPicker);
  $('btnWelcomeJson').addEventListener('click', triggerLocalJsonPicker);
  $('btnWelcomePick').addEventListener('click', () => {
    openProjectPopover();
    if (state.serverOnline) pickDirectoryFlow();
    else {
      $('analyzePathInput').focus();
      showToast('当前后端未连接：可直接拖入本地快照 JSON，或启动 CodeLattice 观测服务后分析新目录', 'warn');
    }
  });
  $('localJsonInput').addEventListener('change', (e) => {
    const f = e.target.files && e.target.files[0];
    if (f) handleLocalFile(f);
  });

  // 热点切换器
  $('btnQuickMenu').addEventListener('click', (e) => {
    e.stopPropagation();
    if ($('quickMenu').classList.contains('open')) closeQuickMenu();
    else openQuickMenu();
  });
  $('btnPrevHot').addEventListener('click', () => stepQuick(-1));
  $('btnNextHot').addEventListener('click', () => stepQuick(1));
  $('btnDetectChanges').addEventListener('click', () => {
    setDrawerOpen(true);
    runDetectChanges();
  });

  // 过滤条与 Tab
  $('btnResetFilter').addEventListener('click', () => {
    state.filter = 'all';
    renderFilterUi();
  });
  document.querySelectorAll('.ebar').forEach(btn => {
    btn.addEventListener('click', () => setFilterCategory(btn.dataset.cat));
  });
  document.querySelectorAll('.cl-tab').forEach(btn => {
    btn.addEventListener('click', () => {
      state.activeTab = btn.dataset.tab;
      renderTabsAndList();
    });
  });

  bindChecklistEvents();
  bindAuditPanelEvents();
  bindSearch();
  bindDragAndDrop();

  $('gitStrip').addEventListener('click', (e) => {
    const btn = e.target.closest('#btnCopyEvidence');
    if (!btn) return;
    e.stopPropagation();
    copyEvidencePackage();
  });
  $('impactPanel').addEventListener('click', (e) => {
    const chk = e.target.closest('[data-impact-check]');
    if (chk) {
      e.stopPropagation();
      toggleStableCheck(chk.dataset.impactCheck);
      return;
    }
    if (e.target.closest('#impactClearSpot')) {
      e.stopPropagation();
      clearSpotlightState();
      showToast('已退出冲击波聚光');
      return;
    }
    if (e.target.closest('#impactReapplySpot')) {
      e.stopPropagation();
      if (state.detectChanges && state.detectChanges.impact) {
        setView(0);
        applyImpactSpotlight(getImpactBundle());
        renderImpactPanel();
      }
      return;
    }
    const focusRow = e.target.closest('[data-imp-focus]');
    if (focusRow) {
      e.stopPropagation();
      const id = focusRow.dataset.impFocus;
      if (id && state.model) {
        focusTarget(id);
        setView(0);
      }
    }
  });

  // 点击外部关闭浮层
  document.addEventListener('click', (e) => {
    if (!$('repoPopWrap').contains(e.target)) closeProjectPopover();
    if (!$('quickSwitch').contains(e.target)) closeQuickMenu();
    if (!e.target.closest('.search-wrap')) $('searchDrop').classList.remove('open');
  });

  // 全局快捷键：Esc 严格分层（浮层/搜索 -> 飞入缩放 -> 右侧抽屉）；I 抽屉；Tab 视图；/ 搜索；1–5 热点/变更
  window.addEventListener('keydown', (e) => {
    const tag = e.target && e.target.tagName;
    const inInput = tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || (e.target && e.target.isContentEditable);
    if (e.key === 'Escape') {
      const popOpen = $('projectPopover').classList.contains('open');
      const quickOpen = $('quickMenu').classList.contains('open');
      const dropOpen = $('searchDrop').classList.contains('open');
      const searchFocused = document.activeElement === $('searchInput');
      e.preventDefault();
      if (popOpen || quickOpen || dropOpen || searchFocused || state.pathFromId) {
        closeProjectPopover();
        closeQuickMenu();
        exitPathTargetPick();
        $('searchDrop').classList.remove('open');
        if (searchFocused) $('searchInput').blur();
        return;
      }
      if (state.flyIn || torus.isFlyIn()) {
        exitFlyIn();
        return;
      }
      if (state.drawerOpen) {
        setDrawerOpen(false);
      }
      return;
    }
    if (e.key === 'Tab' && !e.metaKey && !e.ctrlKey && !e.altKey) {
      e.preventDefault();
      if (inInput && e.target !== $('searchInput')) return; // 表单输入框内保留正常 Tab 导航
      if (state.model) setView(state.view === 0 ? 1 : 0);
    } else if (e.key === '/' && !inInput && !e.metaKey && !e.ctrlKey && !e.altKey) {
      e.preventDefault();
      $('searchInput').focus();
      $('searchInput').select();
    } else if ((e.key === 'i' || e.key === 'I') && !inInput && !e.metaKey && !e.ctrlKey && !e.altKey) {
      e.preventDefault();
      setDrawerOpen(!state.drawerOpen);
    } else if (!inInput && !e.metaKey && !e.ctrlKey && !e.altKey && /^[1-5]$/.test(e.key)) {
      const idx = parseInt(e.key, 10) - 1;
      const item = (state.quickList || [])[idx];
      if (item) {
        state.quickIndex = idx;
        focusTarget(item.id);
        showToast(`已聚焦 #${idx + 1}：${item.name}`);
      }
    }
  });
}

/* ==================== 启动流程 ==================== */
async function bootstrap() {
  bindEvents();
  setDrawerOpen(false, { silent: true });
  setView(0);
  state.ready = true;

  // 初始语言下拉默认集合
  const langSel = $('analyzeLangSelect');

  const params = new URLSearchParams(location.search);
  const urlSnapshot = params.get('snapshot');
  const urlSnapId = params.get('id');

  if (location.protocol === 'file:') {
    // file:// 纯离线模式：绝不发起 /api 网络请求，零报错直接进入本地 JSON 模式
    updateServerStatusUi(false);
    $('ppServerStatus').textContent = 'file:// 本地离线模式';
    $('wsStatusLine').textContent = '当前为本地文件离线模式。可将 webui.snapshot.v1 的 .json 文件直接拖入窗口，或点击「加载本地快照 JSON」选择文件。';
    $('welcomeState').classList.remove('hidden');
    renderSnapshotList();
    if (urlSnapshot) {
      try {
        const { payload, meta } = await fetchSnapshotFromUrl(urlSnapshot);
        loadSnapshotObject(payload, meta);
      } catch (err) {
        showToast(`URL 快照加载失败：${err.message}`, 'err');
      }
    }
    return;
  }

  const [healthRes, snapsRes] = await Promise.all([
    api.getHealth().catch(() => null),
    api.listSnapshots().catch(() => null)
  ]);

  if (healthRes) {
    updateServerStatusUi(true);
    state.health = healthRes;
    if (Array.isArray(healthRes.supportedLanguages) && healthRes.supportedLanguages.length) {
      const langs = [...new Set([...DEFAULT_LANGS, ...healthRes.supportedLanguages])];
      langSel.innerHTML = langs.map(l => `<option value="${escapeHtml(l)}">${l === 'auto' ? 'auto · 自动识别' : escapeHtml(l)}</option>`).join('');
    }
  } else {
    updateServerStatusUi(false);
  }
  if (Array.isArray(snapsRes)) state.snapshots = snapsRes;
  renderSnapshotList();

  // 1) URL 显式指定快照 JSON 地址
  if (urlSnapshot) {
    try {
      const { payload, meta } = await fetchSnapshotFromUrl(urlSnapshot);
      if (loadSnapshotObject(payload, meta)) return;
    } catch (err) {
      showToast(`URL 快照加载失败：${err.message}`, 'warn');
    }
  }

  // 2) 在线服务：按 ?id= 或自动加载快照库最新一份有效快照
  if (state.serverOnline) {
    if (urlSnapId) {
      const ok = await loadSnapshotById(urlSnapId);
      if (ok) return;
    }
    if (!state.snapshots.length) await refreshSnapshots();
    for (const s of (state.snapshots || []).slice(0, 5)) {
      if (!s || !s.id) continue;
      const ok = await loadSnapshotById(s.id);
      if (ok) return;
    }
    $('wsStatusLine').textContent = state.snapshots.length
      ? '已有快照读取异常，可尝试重新分析项目或加载本地 JSON 快照文件。'
      : '观测服务已连接，快照库暂无快照。点击「选择项目文件夹开始分析」生成第一份真实图谱快照。';
    $('welcomeState').classList.remove('hidden');
    return;
  }

  // 3) 后端不可达：干净离线提示 + 本地 JSON 加载
  $('wsStatusLine').textContent = '未连接到 CodeLattice 观测服务（纯静态/离线模式）。可直接拖入本地 .json 快照离线浏览全部真实符号与调用关系。';
  $('welcomeState').classList.remove('hidden');
  renderRightPanelEmpty('离线模式下请拖入本地快照 JSON，或连接观测舱服务。');
}

bootstrap().catch((err) => {
  // 终极兜底：绝不产生未捕获异常
  showToast(`初始化异常：${err && err.message ? err.message : err}`, 'err');
});

/* ==================== 只读调试接口（自动化测试核验真实数据与星对星光束） ==================== */
window.__observatory = {
  getState() {
    const a = state.analysis;
    return {
      ready: state.ready,
      serverOnline: state.serverOnline,
      hasModel: !!state.model,
      rootLabel: state.model ? state.model.meta.rootLabel : '',
      root: state.model ? state.model.meta.root : '',
      language: state.model ? state.model.meta.language : '',
      currentSnapshotId: state.currentSnapshotId,
      symbolCount: state.model ? state.model.summary.symbolCount : 0,
      edgeCount: state.model ? state.model.summary.edgeCount : 0,
      graphNodesTotal: state.model ? state.model.graphNodesTotal : 0,
      exploreSymbolCount: state.model ? state.model.exploreSymbolCount : 0,
      searchCatalogSize: state.model ? state.model.searchCatalog.length : 0,
      truncated: state.model ? state.truncated || state.model.truncated : false,
      view: state.view,
      drawerOpen: state.drawerOpen,
      flyIn: !!(state.flyIn || torus.isFlyIn()),
      flyInLabel: state.flyIn ? state.flyIn.label : (torus.flyInLabel || null),
      focalId: a ? a.focal.id : null,
      focalName: a ? a.focal.name : null,
      focalFile: a ? a.focal.file : null,
      focalLine: a ? a.focal.line : null,
      sectorCount: state.model ? state.model.sectors.length : 0,
      sectorLabels: state.model ? state.model.sectors.map(s => s.label) : [],
      sectorShortLabels: state.model ? state.model.sectors.map(s => s.shortLabel || s.label) : [],
      ambientChordCount: state.model && state.model.ambientChords ? state.model.ambientChords.length : 0,
      hop2Count: a ? (a.metrics.hop2Count || 0) : 0,
      metrics: a ? { ...a.metrics } : null,
      filter: state.filter,
      activeTab: state.activeTab,
      expandedRow: state.expandedRow,
      pendingReview: a ? a.metrics.review : 0,
      totalReview: a ? a.metrics.reviewTotal : 0,
      quickCount: state.quickList.length,
      quickNames: state.quickList.map(q => q.name),
      quickGitFlags: state.quickList.map(q => q.isGit),
      dcRisk: state.detectChanges ? state.detectChanges.risk : null,
      dcChangedFiles: state.detectChanges ? state.detectChanges.changedFileCount : null,
      dcChangedSymbols: state.detectChanges ? state.detectChanges.changedSymbolCount : null,
      dcReviewChecklistCount: state.detectChanges ? state.detectChanges.reviewChecklist.length : 0,
      chordCount: a ? a.chords.length : 0,
      allItemsCount: a ? a.allItems.length : 0,
      drawerMode: state.drawerMode,
      spotlight: state.spotlight ? { ...state.spotlight } : null,
      pathFromId: state.pathFromId,
      pathChain: state.pathChain ? {
        mode: state.pathChain.mode,
        fromId: state.pathChain.fromId,
        toId: state.pathChain.toId,
        nodeIds: (state.pathChain.nodes || []).map(n => n.id),
        edgeCount: (state.pathChain.edges || []).length
      } : null,
      impactInfo: state.detectChanges && state.detectChanges.impact ? {
        matchedIds: state.detectChanges.impact.matchedIds || [],
        hop1Count: (state.detectChanges.impact.hop1 || []).length,
        hop2Count: (state.detectChanges.impact.hop2 || []).length,
        nodeCount: (state.detectChanges.impact.nodes || []).length,
        edgeCount: (state.detectChanges.impact.edges || []).length
      } : null,
      auditLoading: state.auditLoading,
      auditError: state.auditError || '',
      auditCounts: state.auditResult ? {
        cycles: (state.auditResult.cycles || []).length,
        hubs: (state.auditResult.hubs || []).length,
        risks: (state.auditResult.risks || []).length,
        islands: (state.auditResult.islands || []).length
      } : null
    };
  },
  getTorusDebug() { return torus.getDebugInfo(); },
  getFlowDebug() { return flow.getDebug(); },
  getAuditResult() { return state.auditResult; },
  runAudit() { return runAudit(); },
  spotlightAuditItem(kind, idx) { return spotlightAuditItem(kind, idx); },
  clearSpotlight() { clearSpotlightState(); renderAuditPanel(); },
  startPathTargetPick() { startPathTargetPick(); },
  tracePath(fromId, toId) { return fetchAndApplyPath({ from: fromId, to: toId }); },
  traceFrom(fromId) { return fetchAndApplyPath({ from: fromId || (state.analysis && state.analysis.focal.id) }); },
  clearPath() { clearPathChain(); },
  runDetectChanges() { return runDetectChanges(); },
  buildEvidenceMarkdown() { return buildEvidenceMarkdown(); },
  copyEvidencePackage() { return copyEvidencePackage(); },
  getImpactBundle() {
    const b = getImpactBundle();
    return {
      changedIds: b.changedIds, hop1: b.hop1, hop2: b.hop2,
      uncheckedCalls: b.uncheckedCalls.map(u => ({ key: u.key, source: u.source, target: u.target, category: u.category })),
      testIds: b.testItems.map(t => t.id)
    };
  },
  search(q) { return computeSearchMatches(q).map(m => ({ id: m.id, name: m.name, file: m.file, line: m.line, type: m.type })); },
  focusNode(id, opts) { focusTarget(id, opts || {}); },
  setDrawerOpen(open) { setDrawerOpen(open); },
  exitFlyIn() { exitFlyIn(); },
  flyInSector(s) { torus.flyInToSector(s); },
  async fetchRemoteNeighbors(id) {
    const sid = state.currentSnapshotId;
    const targetId = id || (state.analysis && state.analysis.focal.id);
    if (!state.model || !sid || !targetId) return null;
    const meta = {};
    const data = await api.fetchNeighbors(sid, targetId, { timeoutMs: 5000, meta });
    return { data, status: meta.status };
  },
  neighborsStatus() { return { disabled: state.neighborsDisabled, cached: state.neighborsCache.size }; },
  loadLocalSnapshotJson(json, meta) { return loadSnapshotObject(json, meta || { isLocalFile: true }); },
  getModelEdgesCountFor(id) {
    if (!state.model) return 0;
    const ins = (state.model.inEdges.get(id) || []).filter(e => ['calls', 'imports', 'related'].includes(e.kind));
    const outs = (state.model.outEdges.get(id) || []).filter(e => ['calls', 'imports', 'related'].includes(e.kind));
    return ins.length + outs.length;
  }
};
