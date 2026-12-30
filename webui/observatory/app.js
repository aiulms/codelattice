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
import { buildSnapshotModel, rebuildSectorsForModel, buildStarPlan, getSymbolAnalysis, applyDetectChanges, computeOneLiner, escapeHtml, shortFileWithLine, mergeRemoteHop2, ensureRemoteNodeRegistered, hydrateRemoteHop1, stableCheckKey, isTestPath, classifyRelation } from './snapshot-adapter.js';
import { TorusCanvas } from './torus-canvas.js';
import { FlowView } from './flow-view.js';

const $ = (id) => document.getElementById(id);
const api = createApiClient('');
const DEFAULT_SEARCH_PLACEHOLDER = '搜索模块或符号…';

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
  dcSeq: 0,
  sectorSortMode: 'dep',
  pinnedModuleKeys: [],
  modFilterQuery: '',
  rankTab: 'modules',
  fnSortMode: 'in',
  focusHistory: [],
  focusHistoryIdx: -1
};

/* ==================== 通用提示 ==================== */
let toastTimer = 0;
function showToast(msg, kind = '') {
  const el = $('toast');
  el.textContent = String(msg || '');
  el.className = kind ? kind : '';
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
  const hasModel = !!state.model;
  const isAudit = state.drawerMode === 'audit' && hasModel;
  const isModules = state.drawerMode === 'modules' && hasModel;
  const isImpact = state.drawerMode === 'impact' && !!(state.detectChanges && state.detectChanges.impact);
  if (state.drawerMode === 'impact' && !isImpact) state.drawerMode = 'symbol';
  if ((state.drawerMode === 'audit' || state.drawerMode === 'modules') && !hasModel) state.drawerMode = 'symbol';
  const panel = $('sidePanel');
  panel.classList.toggle('audit-mode', isAudit);
  panel.classList.toggle('modules-mode', isModules);
  panel.classList.toggle('impact-mode', isImpact);

  const hasImpact = !!(state.detectChanges && state.detectChanges.impact);
  const impTab = $('btnDrawerModeImpact');
  if (impTab) impTab.style.display = hasImpact ? 'inline-flex' : 'none';
  document.querySelectorAll('.sp-mode-tab').forEach(btn => {
    const active = btn.dataset.dmode === state.drawerMode;
    btn.classList.toggle('active', active);
    btn.setAttribute('aria-selected', active ? 'true' : 'false');
  });

  const modBtn = $('btnOpenModules');
  if (modBtn) modBtn.classList.toggle('active', isModules && state.drawerOpen);

  $('auditPanel').style.display = isAudit ? 'flex' : 'none';
  $('modulesPanel').style.display = isModules ? 'flex' : 'none';
  $('impactPanel').style.display = isImpact ? 'block' : 'none';
  if (isAudit) renderAuditPanel();
  if (isModules) renderModulesPanel();
  if (isImpact) renderImpactPanel();
}

function updateHistoryButtons() {
  const canBack = state.focusHistoryIdx > 0;
  const canFwd = state.focusHistoryIdx >= 0 && state.focusHistoryIdx < state.focusHistory.length - 1;
  ['btnHistBack', 'btnHudBack'].forEach(id => {
    const el = $(id);
    if (el) el.disabled = !canBack;
  });
  ['btnHistFwd', 'btnHudFwd'].forEach(id => {
    const el = $(id);
    if (el) el.disabled = !canFwd;
  });
  const wrap = $('hudHistWrap');
  if (wrap) wrap.style.display = state.focusHistory.length > 1 ? 'inline-flex' : 'none';
}

function pushFocusHistory(nodeId) {
  if (!nodeId) return;
  const cur = state.focusHistory[state.focusHistoryIdx];
  if (cur === nodeId) {
    updateHistoryButtons();
    return;
  }
  if (state.focusHistoryIdx < state.focusHistory.length - 1) {
    state.focusHistory = state.focusHistory.slice(0, state.focusHistoryIdx + 1);
  }
  state.focusHistory.push(nodeId);
  if (state.focusHistory.length > 50) {
    state.focusHistory = state.focusHistory.slice(state.focusHistory.length - 50);
  }
  state.focusHistoryIdx = state.focusHistory.length - 1;
  updateHistoryButtons();
}

function goFocusHistory(delta) {
  const nextIdx = state.focusHistoryIdx + delta;
  if (nextIdx < 0 || nextIdx >= state.focusHistory.length) return false;
  state.focusHistoryIdx = nextIdx;
  const targetId = state.focusHistory[nextIdx];
  updateHistoryButtons();
  focusTarget(targetId, { skipHistory: true, animateCamera: true });
  return true;
}

function recomputeSectorTopTargets() {
  const model = state.model;
  if (!model) { state.sectorTopTarget = []; return; }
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
}

function updateModuleSortControls() {
  const m = state.model;
  const mode = state.sectorSortMode === 'size' ? 'size' : 'dep';
  const isFn = state.rankTab === 'functions';
  const sortBtn = $('btnSortMode');
  if (sortBtn) {
    sortBtn.textContent = mode === 'size' ? '排序: 体量' : '排序: 被依赖';
    sortBtn.title = mode === 'size'
      ? '当前按全量符号体量排前 6 模块 · 点击切换为按被依赖数量优先'
      : '当前按被依赖数量优先排前 6 模块（无依赖时回退按全量符号体量）· 点击切换为按体量';
  }
  const modBtn = $('btnOpenModules');
  const totalMods = m && Array.isArray(m.allModules) ? m.allModules.length : 0;
  if (modBtn) {
    modBtn.textContent = totalMods > 0 ? `排行 · ${totalMods} 模块` : '排行与模块';
  }
  const cntBadge = $('spModCount');
  if (cntBadge) cntBadge.textContent = totalMods > 1 ? String(totalMods) : '';

  const tMod = $('btnRankModules'), tFn = $('btnRankFunctions');
  if (tMod) tMod.classList.toggle('active', !isFn);
  if (tFn) tFn.classList.toggle('active', isFn);
  const modSortWrap = $('mpModSortWrap'), fnSortWrap = $('mpFnSortWrap');
  if (modSortWrap) modSortWrap.style.display = isFn ? 'none' : 'grid';
  if (fnSortWrap) fnSortWrap.style.display = isFn ? 'grid' : 'none';
  const filterInp = $('modFilterInput');
  if (filterInp) filterInp.placeholder = isFn ? '筛选函数名、模块或文件路径…' : '筛选模块或项目名…';

  const bDep = $('btnModSortDep');
  const bSize = $('btnModSortSize');
  if (bDep) bDep.classList.toggle('active', mode === 'dep');
  if (bSize) bSize.classList.toggle('active', mode === 'size');
  const bFnIn = $('btnFnSortIn'), bFnTot = $('btnFnSortTotal');
  if (bFnIn) bFnIn.classList.toggle('active', state.fnSortMode !== 'total');
  if (bFnTot) bFnTot.classList.toggle('active', state.fnSortMode === 'total');

  const clearBtn = $('btnClearPins');
  if (clearBtn) clearBtn.style.display = (!isFn && state.pinnedModuleKeys.length > 0) ? 'inline' : 'none';
}

function applySectorSortAndPins(nextSortMode, nextPinnedKeys, opts = {}) {
  if (!state.model) return false;
  const mode = nextSortMode === 'size' ? 'size' : 'dep';
  const pins = Array.isArray(nextPinnedKeys) ? nextPinnedKeys.filter(Boolean).slice(0, 2) : state.pinnedModuleKeys.slice();
  state.sectorSortMode = mode;
  state.pinnedModuleKeys = pins;
  rebuildSectorsForModel(state.model, { sortMode: mode, pinnedKeys: pins });
  recomputeSectorTopTargets();
  torus.setData(state.model, buildStarPlan(state.model, state.detectChanges));
  updateModuleSortControls();

  const curFocalId = opts.focusNodeId || (state.analysis ? state.analysis.focal.id : state.model.defaultFocalId);
  if (curFocalId) {
    focusTarget(curFocalId, {
      animateCamera: opts.animateCamera !== false,
      keepDrawerMode: !!opts.keepDrawerMode,
      skipHistory: !!opts.skipHistory,
      silent: true
    });
  }
  if (state.drawerMode === 'modules') renderModulesPanel();
  return true;
}

function openModulesDrawer() {
  if (!state.model) {
    showToast('请先加载项目快照', 'warn');
    return;
  }
  state.drawerMode = 'modules';
  setDrawerOpen(true, { silent: true });
  syncDrawerModeUi();
}

function focusModuleByKey(modKey, opts = {}) {
  if (!state.model || !modKey) return false;
  const mod = (state.model.allModules || []).find(x => x.key === modKey);
  if (!mod) return false;

  if (!mod.hasSampledStars && !mod.topNodeId) {
    showToast(`模块「${mod.label}」暂无抽入图谱的符号节点，请先确认该目录已被语言分析器覆盖`, 'warn');
    return false;
  }

  // 若模块当前被折叠在「其他 N 个模块」里，自动将其置顶请上主星环（保留最近 2 个置顶席位）
  if (!mod.inTopRing && mod.hasSampledStars) {
    const nextPins = [mod.key, ...state.pinnedModuleKeys.filter(k => k !== mod.key)].slice(0, 2);
    applySectorSortAndPins(state.sectorSortMode, nextPins, {
      focusNodeId: mod.topNodeId || undefined,
      animateCamera: true,
      keepDrawerMode: !!opts.keepDrawerMode
    });
    const updated = (state.model.allModules || []).find(x => x.key === modKey);
    if (updated && updated.inTopRing) torus.focusSector(updated.sectorIndex);
    showToast(`已将模块「${mod.label}」置顶至主星环并聚焦`);
    return true;
  }

  if (state.view !== 0) setView(0);
  if (mod.topNodeId) {
    focusTarget(mod.topNodeId, { animateCamera: true, keepDrawerMode: !!opts.keepDrawerMode });
  }
  if (mod.inTopRing && mod.sectorIndex != null) {
    torus.focusSector(mod.sectorIndex);
  }
  showToast(`已定位模块「${mod.label}」`);
  return true;
}

function togglePinModule(modKey) {
  if (!state.model || !modKey) return;
  const exists = state.pinnedModuleKeys.includes(modKey);
  const nextPins = exists
    ? state.pinnedModuleKeys.filter(k => k !== modKey)
    : [modKey, ...state.pinnedModuleKeys.filter(k => k !== modKey)].slice(0, 2);
  applySectorSortAndPins(state.sectorSortMode, nextPins, { keepDrawerMode: true, animateCamera: false, skipHistory: true });
  showToast(exists ? '已取消置顶，按当前排序重排星环' : '已置顶到主星环前排');
}

function renderModulesPanel() {
  const listEl = $('modList');
  const metaEl = $('mpMetaLine');
  if (!listEl || !state.model) return;
  updateModuleSortControls();

  const q = String(state.modFilterQuery || '').trim().toLowerCase();

  if (state.rankTab === 'functions') {
    const baseList = Array.isArray(state.model.rankedSymbols) ? state.model.rankedSymbols.slice() : [];
    const byTotal = state.fnSortMode === 'total';
    if (byTotal) {
      baseList.sort((a, b) => (b.totalCalls - a.totalCalls) || (b.fanIn - a.fanIn) || a.name.localeCompare(b.name));
    }
    const filtered = q
      ? baseList.filter(s =>
        s.name.toLowerCase().includes(q)
        || (s.file || '').toLowerCase().includes(q)
        || (s.moduleLabel || '').toLowerCase().includes(q))
      : baseList;

    metaEl.textContent = byTotal
      ? `本地符号共列前 ${baseList.length} 名 · 按调用进出总热度排序（点击直接聚焦）`
      : `本地符号共列前 ${baseList.length} 名 · 按被调用次数（被依赖最多）排序（点击直接聚焦）`;

    if (!filtered.length) {
      listEl.innerHTML = `<div class="cl-empty">${q ? `没有匹配「${escapeHtml(q)}」的函数或文件。` : '当前快照中没有可排行的本地函数调用记录。'}</div>`;
      return;
    }

    const maxMetric = Math.max(1, ...filtered.map(s => byTotal ? s.totalCalls : s.fanIn));
    listEl.innerHTML = filtered.slice(0, 60).map((s, idx) => {
      const rank = idx + 1;
      const metric = byTotal ? s.totalCalls : s.fanIn;
      const pct = Math.max(6, Math.round((metric / maxMetric) * 100));
      const topCls = rank <= 3 ? ' is-top3' : '';
      const activeCls = state.analysis && state.analysis.focal.id === s.id ? ' is-cur' : '';
      const mainPill = byTotal
        ? `<span class="rk-pill${rank <= 3 ? ' is-hot' : ' is-sky'}">总调 ${s.totalCalls}</span>`
        : `<span class="rk-pill${rank <= 3 ? ' is-hot' : ' is-sky'}">被调 ${s.fanIn}</span>`;
      const modExtPill = s.extCallerModules > 0
        ? `<span class="rk-pill is-cyan">跨 ${s.extCallerModules} 模块</span>`
        : '';
      const candWarn = s.candidateIn > 0 && s.candidateIn >= s.confirmedIn
        ? '<span class="rk-pill is-amber">含待核对</span>'
        : '';
      const loc = s.file ? (s.line ? `${s.file}:${s.line}` : s.file) : '';
      return `<div class="mp-row fn-row${topCls}${activeCls}" data-fn-id="${escapeHtml(s.id)}" style="--bar-pct:${pct}%;" role="button" tabindex="0" title="${escapeHtml(s.name)} · ${escapeHtml(loc)}">
        <div class="mp-row-top">
          <span class="mp-rank${topCls}">${rank}</span>
          <span class="mp-name">${escapeHtml(s.name)}</span>
          ${mainPill}${modExtPill}
        </div>
        <div class="mp-row-sub">
          ${s.moduleLabel ? `<span class="rk-mod-tag">${escapeHtml(s.moduleLabel)}</span>` : ''}
          ${candWarn}
          <span class="mp-path" title="${escapeHtml(loc)}">${escapeHtml(loc)}</span>
        </div>
      </div>`;
    }).join('');
    return;
  }

  const all = state.model.allModules || [];
  const filtered = q
    ? all.filter(m => m.label.toLowerCase().includes(q) || m.key.toLowerCase().includes(q))
    : all;

  const topCount = all.filter(m => m.inTopRing).length;
  const hiddenCount = Math.max(0, all.length - topCount);
  const modeNote = state.sectorSortMode === 'size'
    ? '按全量符号体量排序'
    : (state.model.hasDependencyRanking ? '按被依赖数排序（同数按直接依赖优先）' : '当前无跨模块依赖，已按全量符号体量排序');
  metaEl.textContent = `共 ${all.length} 个模块（主环 ${topCount}${hiddenCount > 0 ? ' · 折叠 ' + hiddenCount : ''}）· ${modeNote}`;

  if (!filtered.length) {
    listEl.innerHTML = `<div class="cl-empty">没有匹配「${escapeHtml(q)}」的模块或项目。</div>`;
    return;
  }

  const isSize = state.sectorSortMode === 'size';
  // 计算相对热度条：按被依赖模式优先用 directDependents 拉开区分度（若全为 0 再用 transitiveDependents）
  const hasDirectSpread = !isSize && filtered.some(m => m.directDependents > 0);
  const metricOf = (m) => isSize ? m.fullSymbols : (hasDirectSpread ? m.directDependents : m.transitiveDependents);
  const maxVal = Math.max(1, ...filtered.map(metricOf));

  listEl.innerHTML = filtered.map(m => {
    const val = metricOf(m);
    const pct = val > 0 ? Math.max(8, Math.round((val / maxVal) * 100)) : 0;
    const topCls = m.rank <= 3 && val > 0 ? ' is-top3' : '';
    const metricBadge = isSize
      ? `<span class="rk-pill${m.rank <= 3 ? ' is-hot' : ' is-sky'}">${m.fullSymbols} 符号</span>`
      : (m.transitiveDependents > 0
        ? (m.directDependents > 0 && m.directDependents !== m.transitiveDependents
          ? `<span class="rk-pill${m.rank <= 3 ? ' is-hot' : ' is-sky'}">直依 ${m.directDependents}</span><span class="rk-pill is-cyan">总 ${m.transitiveDependents}</span>`
          : `<span class="rk-pill${m.rank <= 3 ? ' is-hot' : ' is-sky'}">被依 ${m.transitiveDependents}</span>`)
        : '<span class="rk-pill is-muted">0 依赖</span>');
    const sizeTxt = `${m.fullSymbols} 符号${m.fullFiles > 0 ? ' · ' + m.fullFiles + ' 文件' : ''}`;
    const langTxt = m.languages && m.languages.length ? ` · ${m.languages.slice(0, 2).join('/')}` : '';
    const stateBadge = m.pinned
      ? '<span class="mp-badge is-pin">置顶</span>'
      : (m.inTopRing ? '<span class="mp-badge is-ring">主环</span>' : '<span class="mp-badge is-fold">折叠</span>');
    const pinBtn = m.hasSampledStars && (!m.inTopRing || m.pinned)
      ? `<button type="button" class="mp-pin-btn" data-pin-mod="${escapeHtml(m.key)}" title="${m.pinned ? '取消置顶' : '固定到主星环前排'}">${m.pinned ? '取消' : '置顶'}</button>`
      : '';
    return `<div class="mp-row ${m.inTopRing ? 'in-ring' : ''}${topCls}" data-mod-key="${escapeHtml(m.key)}" style="--bar-pct:${pct}%;" role="button" tabindex="0" title="${escapeHtml(m.label)} · 点击定位并聚焦该模块">
      <div class="mp-row-top">
        <span class="mp-rank${topCls}">${m.rank}</span>
        <span class="mp-dot" style="background:${m.color};"></span>
        <span class="mp-name">${escapeHtml(m.label)}</span>
        ${metricBadge}
        ${pinBtn}
      </div>
      <div class="mp-row-sub">${stateBadge}<span class="mp-size">${escapeHtml(sizeTxt + langTxt)}</span></div>
    </div>`;
  }).join('');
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
  onOpenModules: () => {
    openModulesDrawer();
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
  state.sectorSortMode = model.sectorSortMode || 'dep';
  state.pinnedModuleKeys = [];
  state.modFilterQuery = '';
  state.focusHistory = [];
  state.focusHistoryIdx = -1;
  const modInput = $('modFilterInput');
  if (modInput) modInput.value = '';
  updateHistoryButtons();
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
  recomputeSectorTopTargets();
  updateModuleSortControls();

  // 顶栏徽标与提示
  $('repoChipLabel').textContent = model.meta.rootLabel || '当前快照';
  $('repoChip').title = `${model.meta.root || model.meta.rootLabel}\n节点 ${model.summary.nodeCount} · 边 ${model.summary.edgeCount} · 符号 ${model.summary.symbolCount}${model.truncated ? '（graph 已截断）' : ''}`;
  const dot = $('repoDot');
  dot.classList.remove('offline');
  dot.classList.toggle('local', !!extraMeta.isLocalFile || !state.serverOnline);
  $('backendBadge').style.display = state.serverOnline ? 'none' : 'inline-block';

  $('btnDetectChanges').classList.remove('has-git');
  $('btnDetectChanges').disabled = false;
  $('btnDetectChanges').textContent = '查改动';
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
  if (!options.skipHistory && analysis.focal && analysis.focal.id) {
    pushFocusHistory(analysis.focal.id);
  }
  if (!options.keepSpotlight) clearSpotlightState();
  if (!options.keepPath) clearPathStateOnly();
  if (!options.keepDrawerMode) state.drawerMode = 'symbol';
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
  const riskDot = $('tcRiskDot');
  if (riskDot) {
    riskDot.className = 'hud-risk-dot ' + (a.riskLevel === 'high' ? 'is-high' : (a.riskLevel === 'mid' ? 'is-mid' : 'is-low'));
  }
  updateTacticalVisibility();

  $('lgBoundarySwatch').classList.toggle('red', a.boundaryAlert);
  $('lgBoundarySwatch').classList.toggle('cyan', !a.boundaryAlert);
  $('lgBoundaryLabel').textContent = a.boundaryAlert ? '风险 / 跨模块与测试' : '跨模块与测试';
}

function formatOneLinerHtml(text) {
  let s = escapeHtml(String(text || ''));
  s = s.replace(/(\d+\s*处待核对)/g, '<strong class="ol-amber">$1</strong>');
  s = s.replace(/(\d+\s*处高置信)/g, '<strong class="ol-sky">$1</strong>');
  s = s.replace(/(涉\s*\d+\s*个文件|\d+\s*个改动文件)/g, '<strong class="ol-hi">$1</strong>');
  s = s.replace(/(高风险|严重风险)/g, '<strong class="ol-red">$1</strong>');
  return s;
}

function renderRightPanelEmpty(msg) {
  $('spModName').textContent = state.model ? state.model.meta.rootLabel : '未加载';
  $('spModDot').style.background = '#64748b';
  $('spKindPill').textContent = '空态';
  $('spLangPill').style.display = 'none';
  $('spSrcPos').textContent = '';
  $('spSym').textContent = '—';
  $('spSym').title = '';
  $('spRiskBadge').textContent = '空态';
  $('spRiskBadge').className = 'risk-badge risk-blue';
  $('spOneLiner').innerHTML = formatOneLinerHtml(msg || '请从星环、搜索或快照列表中选择符号。');
  $('spFactFiles').innerHTML = '波及 <strong>0</strong> 文件';
  $('spFactTests').innerHTML = '关联测试 <strong>0</strong>';
  $('spFactTests').classList.remove('is-ok');
  $('evValAll').textContent = '0';
  $('evVal1').textContent = '0';
  $('evVal2').textContent = '0';
  $('evVal3').textContent = '0';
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
  const secLabel = f.origBucketLabel || (a.sector ? a.sector.label : (f.moduleKey || '模块'));
  const secColor = (a.sector && a.sector.c0) ? a.sector.c0 : '#38bdf8';
  const langLabel = f.language || (state.model.meta.language !== 'auto' ? state.model.meta.language : '');
  $('spModName').textContent = secLabel;
  $('spModDot').style.background = secColor;
  $('spModPill').title = `模块键：${f.moduleKey || ''}${f.modulePath ? ' · modulePath: ' + f.modulePath : ''}`;
  $('spKindPill').textContent = f.kindLabel || '符号';
  const langEl = $('spLangPill');
  if (langLabel && langLabel !== f.kindLabel) {
    langEl.textContent = langLabel;
    langEl.style.display = 'inline-flex';
  } else {
    langEl.style.display = 'none';
  }

  const spSym = $('spSym');
  spSym.textContent = f.name;
  spSym.title = `${f.fullLabel || f.name}\n${shortPathForHud(f.file, f.line)}${f.visibility ? '\n可见性：' + f.visibility : ''}`;

  const rb = $('spRiskBadge');
  rb.textContent = a.badge.text;
  rb.className = 'risk-badge ' + a.badge.cls;

  $('spOneLiner').innerHTML = formatOneLinerHtml(a.oneLiner);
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
  $('spFactFiles').innerHTML = `波及 <strong>${m.files}</strong> 文件`;
  $('spFactTests').innerHTML = `关联测试 <strong>${m.tests}</strong>`;
  $('spFactTests').classList.toggle('is-ok', m.tests > 0);

  const total = m.confirmed + m.review + m.boundary;
  $('evValAll').textContent = String(total);
  $('evVal1').textContent = String(m.confirmed);
  $('evVal2').textContent = String(m.review);
  $('evVal2').style.color = m.review > 0 ? '#fbbf24' : '#34d399';
  $('evVal3').textContent = String(m.boundary);
  $('evVal3').style.color = a.boundaryAlert ? '#ff8fa0' : '#2dd4bf';
  $('ebarBoundary').title = `跨模块 / 跨语言 FFI / 测试边界共 ${m.boundary} 条（含关联测试 ${m.tests} 个）`;
  const bDot = $('fcDotBoundary');
  if (bDot) {
    bDot.classList.toggle('fc-red', !!a.boundaryAlert);
    bDot.classList.toggle('fc-cyan', !a.boundaryAlert);
  }

  $('spOneLiner').innerHTML = formatOneLinerHtml(a.oneLiner);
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
  document.querySelectorAll('.fchip').forEach(btn => {
    const c = btn.dataset.cat;
    btn.classList.toggle('active', f === c);
  });
  torus.setFilter(f);
  flow.setFilter(f);
}

function setFilterCategory(cat) {
  if (cat === 'all') {
    state.filter = 'all';
  } else {
    state.filter = (state.filter === cat) ? 'all' : cat;
  }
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

  const bridgeLabel = item.edgeKind === 'bridges'
    ? (item.bridgeKind === 'go-cgo' ? 'CGO' : (item.bridgeKind === 'napi' ? 'NAPI' : (item.bridgeKind === 'cangjie-ffi' ? 'FFI' : '跨语言桥')))
    : '';
  const rightTag = tabKind === 'review'
    ? (item.direction === 'in' ? '上游' : '下游')
    : (bridgeLabel || (item.isTest ? '测试' : (item.isFfi ? 'FFI' : (item.category === 'candidate' ? '待核对' : (item.crossModule ? '跨模块' : (item.edgeKind === 'related' ? '关联' : '调用'))))));
  const tagTone = item.isTest ? 'is-green'
    : ((item.isFfi || item.edgeKind === 'bridges') ? 'is-cyan'
      : (item.category === 'candidate' ? 'is-amber'
        : (item.crossModule ? 'is-sky' : 'is-neutral')));

  const fileShort = item.fileLine || '';
  const reasonText = item.reviewed ? `${item.reasonZh}（已核对）` : item.reasonZh;
  const confText = item.confidence != null ? `置信度 ${(item.confidence * 100).toFixed(0)}%` : '未标注置信度';
  const bridgeMeta = item.edgeKind === 'bridges' && item.externalName
    ? ` · ${item.sourceLanguage || '?'}→${item.targetLanguage || '?'} (${item.externalName})`
    : '';
  const rawLine = `${item.rawReason || item.edgeKind}${bridgeMeta} · ${confText}`;
  const tipReason = `${item.fullLabel || item.name}\n${fileShort}\n原因：${item.reasonZh}\n原始编码：${item.rawReason || '(无)'}${bridgeMeta}\n边类型：${item.edgeKind} · ${confText}${item.crossModule ? '\n跨模块边' : ''}`;

  return `<div class="crow ${item.reviewed ? 'done' : ''} ${expanded ? 'expanded' : ''}" data-key="${escapeHtml(item.key)}" data-other="${escapeHtml(item.otherId)}" title="单击展开原因并脉冲星环光束 · 双击设为当前焦点">
    <div class="crow-top">
      <span class="c-dot ${dotCls}"></span>
      <span class="crow-sym" title="${escapeHtml(item.fullLabel || item.name)}">${escapeHtml(item.name)}</span>
      <span class="crow-dir ${tagTone}">${rightTag}</span>
      ${checkBtn}
      <span class="crow-chevron">▾</span>
    </div>
    <div class="crow-sub"><span class="crow-file" title="${escapeHtml(fileShort)}">${escapeHtml(fileShort)}</span></div>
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

  let evidenceHtml = '';
  if (state.activeTab === 'review' && a.focal && Array.isArray(a.focal.unresolvedCalls) && a.focal.unresolvedCalls.length > 0) {
    const sites = a.focal.unresolvedCalls.slice(0, 8);
    const totalSites = a.focal.unresolvedCount || sites.length;
    const itemsHtml = sites.map(s => {
      const cands = Array.isArray(s.candidateIds)
        ? s.candidateIds
            .map(cid => {
              const node = state.model && state.model.nodesById.get(String(cid));
              if (!node) return '';
              return `<button type="button" class="sp-action-chip" data-focus-cand="${escapeHtml(node.id)}" title="跳转焦点到候选 ${escapeHtml(node.fullLabel || node.name)}">${escapeHtml(node.name)}</button>`;
            })
            .filter(Boolean)
            .join(' ')
        : '';
      const lineTxt = s.line ? `:${s.line}` : '';
      return `<div class="crow"><div class="crow-top"><span class="c-dot cd-amber"></span><span class="crow-sym">${escapeHtml(s.callee || '(未命名)')}${escapeHtml(lineTxt)}</span><span class="crow-dir is-amber">未解析</span></div><div class="crow-sub"><span class="crow-file">${escapeHtml(s.reason || 'call-target-unresolved')}${cands ? ` · 候选 ${cands}` : ''}</span></div></div>`;
    }).join('');
    evidenceHtml = `<div class="cl-evidence-block"><div class="cl-empty" style="padding:6px 10px;text-align:left;">调用证据 · 未解析/歧义调用点（${sites.length}/${totalSites}）</div>${itemsHtml}</div>`;
  }

  if (!rows.length && !evidenceHtml) {
    list.innerHTML = `<div class="cl-empty">${escapeHtml(emptyMsg)}</div>`;
  } else {
    list.innerHTML = (rows.length ? rows.map(it => buildCrowHtml(it, state.activeTab)).join('') : '') + evidenceHtml;
    if (evidenceHtml) {
      list.querySelectorAll('[data-focus-cand]').forEach(btn => {
        btn.addEventListener('click', ev => {
          ev.stopPropagation();
          selectFocal(btn.dataset.focusCand);
        });
      });
    }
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
  copyBtn.title = `复制相对位置 ${posText}`;
  copyBtn.addEventListener('click', async (e) => {
    e.stopPropagation();
    e.preventDefault();
    await copyTextToClipboard(posText);
    box.dataset.copied = posText;
    copyBtn.textContent = '已复制';
    showToast(`已复制位置：${posText}`);
    setTimeout(() => { if (copyBtn.isConnected) copyBtn.textContent = '复制位置'; }, 1200);
  });
  const openLink = document.createElement('a');
  openLink.className = 'src-op src-vscode-link';
  openLink.href = data.editorUrl || '#';
  openLink.target = '_blank';
  openLink.rel = 'noopener noreferrer';
  openLink.textContent = 'VS Code 打开';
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
    const lbl = btn.querySelector('.chip-lbl');
    if (lbl) lbl.textContent = '查看源码';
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
  const lbl = btn.querySelector('.chip-lbl');
  if (lbl) lbl.textContent = '收起源码';
  btn.classList.add('active');
  box.style.display = 'block';
  const focalId = f.id;
  fetchSourceInto(box, f.file, f.line || 1, 7, '焦点定义位置',
    () => state.focalSourceOpen && !!state.analysis && state.analysis.focal.id === focalId);
}

/* ==================== 数字键 1–5 快捷跳转列表（Git 变更优先，其次被调排行前 5） ==================== */
function buildQuickList() {
  const m = state.model;
  if (!m) {
    state.quickList = [];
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
      gitItems.push({ id: nodeId, name: node.name, isGit: true });
    }
  }

  const hotItems = [];
  for (const s of (m.rankedSymbols || [])) {
    if (seen.has(s.id)) continue;
    seen.add(s.id);
    hotItems.push({ id: s.id, name: s.name, isGit: false });
    if (hotItems.length >= 8) break;
  }
  if (hotItems.length < 8) {
    for (const n of (m.quickHotspots || [])) {
      if (n.kind !== 'symbol' || seen.has(n.id)) continue;
      seen.add(n.id);
      hotItems.push({ id: n.id, name: n.name, isGit: false });
      if (hotItems.length >= 8) break;
    }
  }

  const navList = [...gitItems.slice(0, 4), ...hotItems].slice(0, 8);
  state.quickList = navList;
  const idx = state.analysis ? navList.findIndex(q => q.id === state.analysis.focal.id) : -1;
  state.quickIndex = idx >= 0 ? idx : 0;
}

function updateQuickActiveUi() {
  if (!state.model) return;
  const navList = state.quickList || [];
  const curId = state.analysis ? state.analysis.focal.id : '';
  const idx = navList.findIndex(q => q.id === curId);
  if (idx >= 0) state.quickIndex = idx;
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
  // 问题排查专注 3 类真实架构隐患（不再与「排行 → 函数排行」重复列高扇入枢纽）
  const hubsCount = Array.isArray(d.hubs) ? d.hubs.length : 0;
  if (hubsCount > 0) {
    html += `<div class="au-rank-banner">
      <span class="arb-txt">另有 <strong>${hubsCount}</strong> 个跨多模块高频被调函数</span>
      <button type="button" class="au-link" id="auGoRankFn">去「排行」查看 →</button>
    </div>`;
  }

  const groups = [
    { key: 'cycles', title: '模块循环互调', tag: '双向依赖', hint: '模块 A→B 与 B→A 真实 CALLS 均大于 0（已排除 imports / related）', dot: 'amber', items: Array.isArray(d.cycles) ? d.cycles : [] },
    { key: 'risks', title: '边界与待核对雷区', tag: 'FFI / 待核对', hint: '按调用方模块统计 FFI、跨语言、低置信及启发式调用', dot: 'cyan', items: Array.isArray(d.risks) ? d.risks : [] },
    { key: 'islands', title: '疑似孤岛', tag: '静态线索，非死代码证明', hint: '外部模块 CALLS 入边为 0（仅作静态线索，非死代码证明）', dot: 'muted', items: Array.isArray(d.islands) ? d.islands : [] }
  ];
  // 按问题数量降序排列（同数量保持固定顺序）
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
      const maxHubFanIn = g.key === 'hubs' ? Math.max(1, ...g.items.map(x => Number(x.fanIn) || 0)) : 1;
      g.items.slice(0, cap).forEach((item, idx) => {
        const active = spotKey === `${g.key}:${idx}`;
        let name = '', badgesHtml = '', sub = '', title = '', pct = 0;
        if (g.key === 'cycles') {
          name = `${item.a} ⇄ ${item.b}`;
          badgesHtml = `<span class="rk-pill is-amber">互调 ${item.ab + item.ba}</span>`;
          sub = `${item.a} → ${item.b} (${item.ab}) · ${item.b} → ${item.a} (${item.ba})`;
          title = `${name}\n双向琥珀光束：保证两个方向都有代表性真实边`;
        } else if (g.key === 'hubs') {
          name = labelById.get(item.id) || item.id;
          pct = Math.max(8, Math.round(((Number(item.fanIn) || 0) / maxHubFanIn) * 100));
          badgesHtml = `<span class="rk-pill${idx < 3 ? ' is-hot' : ' is-sky'}">被调 ${item.fanIn}</span><span class="rk-pill is-cyan">${item.callerModules} 模块</span>`;
          const nb = (d.nodes || []).find(n => n && n.id === item.id);
          sub = nb && nb.file ? `${nb.file}${nb.line ? ':' + nb.line : ''}` : item.id;
          title = `${name}\n${sub}\n多方向真实汇入光束`;
        } else if (g.key === 'risks') {
          name = item.module;
          const parts = [];
          if (item.ffi > 0) parts.push(`<span class="rk-pill is-cyan">FFI ${item.ffi}</span>`);
          if (item.crossLang > 0) parts.push(`<span class="rk-pill is-sky">跨语言 ${item.crossLang}</span>`);
          if (item.review > 0 || !parts.length) parts.push(`<span class="rk-pill is-amber">待核对 ${item.review}</span>`);
          badgesHtml = parts.join('');
          sub = `按调用方模块统计 · 代表证据 ${item.edges ? item.edges.length : 0} 条`;
          title = `${item.module} 边界聚集\n青色边界光束高亮代表性 CALLS 证据`;
        } else {
          name = item.module;
          badgesHtml = `<span class="rk-pill is-muted">${item.symbolCount} 符号</span>`;
          sub = '外部 CALLS 入边为 0 · 静态线索，非死代码证明';
          title = `${item.module} 疑似孤岛\n静态线索，非死代码证明：仅点亮该模块真实星点，不绘制虚构边`;
        }
        const rankHtml = g.key === 'hubs' ? `<span class="mp-rank${idx < 3 ? ' is-top3' : ''}">${idx + 1}</span>` : `<i class="au-dot ${g.dot}"></i>`;
        html += `<button type="button" class="au-item ${active ? 'active' : ''}${pct > 0 ? ' has-bar' : ''}" data-au-kind="${g.key}" data-au-idx="${idx}"${pct > 0 ? ` style="--bar-pct:${pct}%;"` : ''} title="${escapeHtml(title)}">
          <div class="au-item-top">${rankHtml}<span class="au-item-name">${escapeHtml(name)}</span><span class="au-badges">${badgesHtml}</span></div>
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
    const goRankBtn = e.target.closest('#auGoRankFn');
    if (goRankBtn) {
      e.stopPropagation();
      state.rankTab = 'functions';
      state.drawerMode = 'modules';
      syncDrawerModeUi();
      return;
    }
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
      btn.textContent = '查改动';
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

/* ==================== 搜索（/ 聚焦，支持模块/项目 + 全量真实符号与文件） ==================== */
function computeSearchMatches(rawQuery) {
  const q = String(rawQuery || '').trim().toLowerCase();
  if (!q || !state.model) return [];
  const scored = [];
  const catalog = state.model.searchCatalog;
  const focalSec = state.analysis ? state.analysis.sectorIndex : -1;

  // 非路径终点选择时，优先匹配模块/项目名，允许直接搜索并定位到任意模块（含被折叠进「其他」的项目）
  if (!state.pathFromId && Array.isArray(state.model.allModules)) {
    for (const mod of state.model.allModules) {
      if (mod.isExternal) continue;
      const lblLc = String(mod.label || '').toLowerCase();
      const keyLc = String(mod.key || '').toLowerCase();
      let score = -1;
      if (lblLc === q || keyLc === q) score = 136;
      else if (lblLc.startsWith(q) || keyLc.startsWith(q)) score = 104;
      else if (lblLc.includes(q) || keyLc.includes(q)) score = 74;
      if (score >= 0) {
        const depBoost = Math.min(mod.transitiveDependents || 0, 20) * 0.5;
        scored.push({
          item: {
            id: `module::${mod.key}`,
            moduleKey: mod.key,
            name: mod.label,
            file: mod.transitiveDependents > 0
              ? `被依赖 ${mod.transitiveDependents} · ${mod.fullSymbols} 符号`
              : `${mod.fullSymbols} 符号${mod.fullFiles ? ' · ' + mod.fullFiles + ' 文件' : ''}`,
            line: null,
            kindLabel: mod.inTopRing ? '模块 · 主环' : '模块 · 折叠',
            type: 'module',
            sectorIndex: mod.sectorIndex,
            inGraph: true
          },
          score: score + depBoost
        });
      }
    }
  }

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
  const kindTag = (m) => m.type === 'module' ? (m.kindLabel || '模块') : (m.type === 'file' ? '文件' : (m.kindLabel || '符号'));
  const scopeLabel = state.searchRemoteTotal > state.model.searchCatalog.length
    ? `全仓索引（${state.searchRemoteTotal} 项）`
    : '全量搜索';
  let html = `<div class="sd-head">${scopeLabel} · 命中前 ${ms.length} 项 · ↑↓ 选择，回车聚焦</div>`;
  ms.forEach((m, i) => {
    const loc = m.type === 'module' ? m.file : (m.file ? (m.line ? `${m.file}:${m.line}` : m.file) : '外部符号');
    const srcTag = m.type === 'module' ? '' : (m.inGraph ? '' : (m.fromSidecar ? ' · 全仓索引' : ' · explore'));
    const modCls = m.type === 'module' ? ' is-mod' : '';
    html += `<button type="button" class="sd-item${modCls} ${i === state.searchSel ? 'sel' : ''}" data-sidx="${i}" title="${escapeHtml(m.name)} · ${escapeHtml(loc)}">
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

  if (m.type === 'module' && m.moduleKey) {
    focusModuleByKey(m.moduleKey);
    return;
  }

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
  $('btnSortMode').addEventListener('click', () => {
    if (!state.model) return;
    const next = state.sectorSortMode === 'dep' ? 'size' : 'dep';
    applySectorSortAndPins(next, state.pinnedModuleKeys, { keepDrawerMode: true, animateCamera: false, skipHistory: true });
    showToast(next === 'dep' ? '已按被依赖数量优先排序主星环' : '已按全量符号体量排序主星环');
  });
  $('btnOpenModules').addEventListener('click', () => {
    if (state.drawerOpen && state.drawerMode === 'modules') {
      setDrawerOpen(false);
      return;
    }
    openModulesDrawer();
  });
  ['btnHistBack', 'btnHudBack'].forEach(id => {
    const el = $(id);
    if (el) el.addEventListener('click', (e) => { e.stopPropagation(); goFocusHistory(-1); });
  });
  ['btnHistFwd', 'btnHudFwd'].forEach(id => {
    const el = $(id);
    if (el) el.addEventListener('click', (e) => { e.stopPropagation(); goFocusHistory(1); });
  });
  document.querySelectorAll('.sp-mode-tab').forEach(btn => {
    btn.addEventListener('click', () => {
      const dm = btn.dataset.dmode;
      if (!dm) return;
      if (dm === 'audit') {
        if (state.auditResult) {
          state.drawerMode = 'audit';
          syncDrawerModeUi();
        } else {
          runAudit();
        }
        return;
      }
      state.drawerMode = dm;
      syncDrawerModeUi();
    });
  });
  ['btnRankModules', 'btnRankFunctions'].forEach(id => {
    const el = $(id);
    if (el) el.addEventListener('click', () => {
      const next = el.dataset.rankTab;
      if (next && next !== state.rankTab) {
        state.rankTab = next;
        renderModulesPanel();
      }
    });
  });
  ['btnFnSortIn', 'btnFnSortTotal'].forEach(id => {
    const el = $(id);
    if (el) el.addEventListener('click', () => {
      const mode = el.dataset.fnsort;
      if (mode && mode !== state.fnSortMode) {
        state.fnSortMode = mode;
        renderModulesPanel();
      }
    });
  });
  ['btnModSortDep', 'btnModSortSize'].forEach(id => {
    const el = $(id);
    if (el) el.addEventListener('click', () => {
      const mode = el.dataset.sort;
      if (mode && mode !== state.sectorSortMode) {
        applySectorSortAndPins(mode, state.pinnedModuleKeys, { keepDrawerMode: true, animateCamera: false, skipHistory: true });
        showToast(mode === 'dep' ? '已按被依赖数量优先排序' : '已按全量符号体量排序');
      }
    });
  });
  $('btnClearPins').addEventListener('click', () => {
    applySectorSortAndPins(state.sectorSortMode, [], { keepDrawerMode: true, animateCamera: false, skipHistory: true });
    showToast('已取消置顶，恢复纯排序结果');
  });
  $('modFilterInput').addEventListener('input', (e) => {
    state.modFilterQuery = e.target.value || '';
    renderModulesPanel();
  });
  $('modList').addEventListener('click', (e) => {
    const pinBtn = e.target.closest('[data-pin-mod]');
    if (pinBtn) {
      e.stopPropagation();
      togglePinModule(pinBtn.dataset.pinMod);
      return;
    }
    const fnRow = e.target.closest('[data-fn-id]');
    if (fnRow) {
      e.stopPropagation();
      const fnId = fnRow.dataset.fnId;
      if (fnId && state.model) {
        if (state.view !== 0) setView(0);
        focusTarget(fnId, { animateCamera: true, openDrawer: true });
        showToast(`已聚焦被调热点：${state.analysis ? state.analysis.focal.name : fnId}`);
      }
      return;
    }
    const row = e.target.closest('[data-mod-key]');
    if (!row) return;
    e.stopPropagation();
    focusModuleByKey(row.dataset.modKey, { keepDrawerMode: false });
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

  $('btnDetectChanges').addEventListener('click', () => {
    setDrawerOpen(true);
    runDetectChanges();
  });

  // 合并后的聚光过滤胶囊与 Tab
  document.querySelectorAll('.fchip').forEach(btn => {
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
    if (!e.target.closest('.search-wrap')) $('searchDrop').classList.remove('open');
  });

  // 全局快捷键：Esc 严格分层（浮层/搜索 -> 飞入缩放 -> 右侧抽屉）；I 抽屉；Tab 视图；/ 搜索；1–5 排行前 5
  window.addEventListener('keydown', (e) => {
    const tag = e.target && e.target.tagName;
    const inInput = tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || (e.target && e.target.isContentEditable);
    if (e.key === 'Escape') {
      const popOpen = $('projectPopover').classList.contains('open');
      const dropOpen = $('searchDrop').classList.contains('open');
      const searchFocused = document.activeElement === $('searchInput');
      e.preventDefault();
      if (popOpen || dropOpen || searchFocused || state.pathFromId) {
        closeProjectPopover();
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
    } else if (e.key === '[' && !inInput && !e.metaKey && !e.ctrlKey && !e.altKey) {
      e.preventDefault();
      goFocusHistory(-1);
    } else if (e.key === ']' && !inInput && !e.metaKey && !e.ctrlKey && !e.altKey) {
      e.preventDefault();
      goFocusHistory(1);
    } else if (e.altKey && e.key === 'ArrowLeft' && !inInput) {
      e.preventDefault();
      goFocusHistory(-1);
    } else if (e.altKey && e.key === 'ArrowRight' && !inInput) {
      e.preventDefault();
      goFocusHistory(1);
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
      sectorSortMode: state.sectorSortMode,
      allModulesCount: state.model && state.model.allModules ? state.model.allModules.length : 0,
      pinnedModuleKeys: state.pinnedModuleKeys.slice(),
      historyLength: state.focusHistory.length,
      historyIndex: state.focusHistoryIdx,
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
  search(q) { return computeSearchMatches(q).map(m => ({ id: m.id, name: m.name, file: m.file, line: m.line, type: m.type, moduleKey: m.moduleKey || null })); },
  focusNode(id, opts) { focusTarget(id, opts || {}); },
  setSectorSortMode(mode) { return applySectorSortAndPins(mode, state.pinnedModuleKeys, { keepDrawerMode: true, animateCamera: false, skipHistory: true }); },
  openModulesDrawer() { openModulesDrawer(); },
  focusModuleByKey(k) { return focusModuleByKey(k); },
  goFocusHistory(delta) { return goFocusHistory(delta); },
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
    const ins = (state.model.inEdges.get(id) || []).filter(e => ['calls', 'bridges', 'imports', 'related'].includes(e.kind));
    const outs = (state.model.outEdges.get(id) || []).filter(e => ['calls', 'bridges', 'imports', 'related'].includes(e.kind));
    return ins.length + outs.length;
  }
};
