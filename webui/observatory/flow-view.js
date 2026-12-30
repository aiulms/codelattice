/**
 * flow-view.js — 三列「调用流向」视图（上游 · 谁调了它 | 当前选中符号 | 下游 · 依赖与测试）
 *
 * 数据纪律：
 * - 所有卡片、连线、文件:行号、置信度、中文原因、Git 变更事实均来自 getSymbolAnalysis 的真实计算结果；
 * - 绝不编造 diff 改前/改后代码行：无真实 diff 文本时展示真实定义元信息或 detect-changes 的改动分类/行区间事实；
 * - 点击卡片高亮并展开真实 reason，点击「设为当前焦点 →」（或双击卡片）逐跳遍历真实调用图。
 */

import { escapeHtml, codeHtml } from './snapshot-adapter.js';

const SVG_NS = 'http://www.w3.org/2000/svg';
const edgeMatchesFilter = (cat, filter) => (filter === 'all' || filter === cat);

function miniTagFor(item) {
  if (item.changed) return `<span class="git-badge-mini ${item.alert ? 'high' : ''}">Git</span>`;
  if (item.reviewed) return '<span class="mini-tag mt-ok">已核对</span>';
  if (item.isTest) return '<span class="mini-tag mt-ok">测试</span>';
  if (item.edgeKind === 'bridges') {
    const label = item.bridgeKind === 'go-cgo' ? 'CGO' : (item.bridgeKind === 'napi' ? 'NAPI' : 'FFI');
    return `<span class="mini-tag mt-bnd">${label}</span>`;
  }
  if (item.isFfi) return '<span class="mini-tag mt-bnd">FFI</span>';
  if (item.category === 'candidate') return '<span class="mini-tag mt-cand">待核对</span>';
  if (item.category === 'boundary') {
    return `<span class="mini-tag mt-bnd">${item.crossLang ? '跨语言' : (item.crossModule ? '跨模块' : '关联')}</span>`;
  }
  if (item.confidence != null) return `<span class="mini-tag mt-conf">${Math.round(item.confidence * 100)}%</span>`;
  return '<span class="mini-tag mt-conf">高置信</span>';
}

function visLabel(v) {
  const map = { public: '公开', pub: '公开', private: '私有', internal: '内部可见' };
  return map[v] || v;
}

export class FlowView {
  constructor(opts) {
    this.flowView = opts.flowView;
    this.flowStage = opts.flowStage;
    this.flowSvg = opts.flowSvg;
    this.flowCallers = opts.flowCallers;
    this.flowHeroCol = opts.flowHeroCol;
    this.flowRightSecs = opts.flowRightSecs;
    this.flowLeftTitle = opts.flowLeftTitle || null;
    this.flowRightTitle = opts.flowRightTitle || null;
    this.btnRetarget = opts.btnRetarget;

    this.onRetarget = opts.onRetarget || (() => {});
    this.onShowMore = opts.onShowMore || (() => {});
    this.onPulseItem = opts.onPulseItem || (() => {});
    this.onPathAction = opts.onPathAction || (() => {});

    this.flowColsEl = this.flowStage.querySelector('#flowCols');
    this.chainWrap = opts.flowChainWrap || this.flowStage.querySelector('#flowChainWrap');
    this.path = null;      // 当前激活链路 { mode, fromId, toId, nodes, edges }；非空时走独立链路分支
    this.picking = false;  // 是否正在顶栏搜索框选择调用终点

    this.active = false;
    this.analysis = null;
    this.filter = 'all';
    this.cards = new Map(); // fkey -> info
    this.edges = [];        // { key, side, cat, el, photon, pts, speed, phase, itemRef }
    this.selectedKey = null;
    this.hoverKey = null;
    this.layoutDirty = true;
    this.time = 0;
    this._last = performance.now();

    this.btnRetarget.addEventListener('click', () => {
      const info = this.selectedKey ? this.cards.get(this.selectedKey) : null;
      if (info && info.otherId) {
        this.onRetarget(info.otherId, info.name);
      }
    });

    this.flowStage.addEventListener('click', (e) => {
      const opBtn = e.target.closest('[data-path-op]');
      if (opBtn) {
        e.stopPropagation();
        this.onPathAction(opBtn.dataset.pathOp);
        return;
      }
      const chainNode = e.target.closest('.chain-node[data-chain-idx]');
      if (chainNode) {
        e.stopPropagation();
        const idx = parseInt(chainNode.dataset.chainIdx, 10) || 0;
        this._selectChainCard(`chain:${idx}`);
        return;
      }
      if (e.target === this.flowStage || e.target === this.flowSvg || e.target.id === 'flowCols') {
        this.selectedKey = null;
        this.updateFlowHighlight();
      }
    });

    this.flowStage.addEventListener('dblclick', (e) => {
      const chainNode = e.target.closest('.chain-node[data-chain-idx]');
      if (!chainNode) return;
      e.preventDefault();
      e.stopPropagation();
      const idx = parseInt(chainNode.dataset.chainIdx, 10) || 0;
      const info = this.cards.get(`chain:${idx}`);
      if (info && info.otherId) this.onRetarget(info.otherId, info.name);
    });

    window.addEventListener('resize', () => {
      if (this.active) this.layoutFlowSvgEdges();
      else this.layoutDirty = true;
    });

    this._running = true;
    const loop = (now) => {
      if (!this._running) return;
      const dt = Math.min(0.05, (now - this._last) / 1000);
      this._last = now;
      if (this.active && !document.hidden) {
        this.time += dt;
        if (this.layoutDirty) this.layoutFlowSvgEdges();
        this._animatePhotons();
      }
      requestAnimationFrame(loop);
    };
    requestAnimationFrame(loop);
  }

  setActive(v) {
    this.active = !!v;
    if (this.active) {
      this.layoutDirty = true;
      requestAnimationFrame(() => {
        this.layoutFlowSvgEdges();
        this.updateFlowHighlight();
      });
    }
  }

  setFilter(f) {
    this.filter = f || 'all';
    this.updateFlowHighlight();
  }

  /** 设置 / 清除链路追踪结果；非空时切换为可横向滚动链路分支，Tab 往返仍由本字段驱动保留 */
  setPath(pathObj) {
    this.path = pathObj || null;
    this.selectedKey = null;
    this.btnRetarget.classList.remove('show');
    this.update(this.analysis);
  }

  setPicking(v) {
    this.picking = !!v;
    const label = this.picking ? '选择终点中…（Esc 取消）' : '选择终点 →';
    this.flowStage.querySelectorAll('[data-path-op="choose-target"]').forEach(btn => {
      btn.textContent = label;
      btn.classList.toggle('picking', this.picking);
    });
  }

  _pathOpsHtml(extraClass = '') {
    return `
      <button type="button" class="flow-op-link ${this.picking ? 'picking' : ''} ${extraClass}" data-path-op="choose-target" title="以当前焦点为起点 A，在顶栏搜索框选择终点 B，追踪最短真实 CALLS 链路">${this.picking ? '选择终点中…（Esc 取消）' : '选择终点 →'}</button>
      <button type="button" class="flow-op-link" data-path-op="trace-entry" title="沿全量真实 CALLS 反向追最近入口，或正向追最近 FFI 边界（6 跳内）">追到入口 / FFI</button>`;
  }

  _selectChainCard(key) {
    this.selectedKey = key;
    for (const [k, info] of this.cards.entries()) {
      if (info.el) info.el.classList.toggle('sel', k === key);
    }
    const info = this.selectedKey ? this.cards.get(this.selectedKey) : null;
    if (info && info.otherId && info.side === 'chain') {
      this.btnRetarget.textContent = `设为当前焦点：${info.name.length > 20 ? info.name.slice(0, 20) + '…' : info.name} →`;
      this.btnRetarget.title = `把 ${info.name}（${info.fileLine || ''}）设为当前焦点`;
      this.btnRetarget.classList.add('show');
    } else {
      this.btnRetarget.classList.remove('show');
    }
  }

  _renderChain() {
    const p = this.path;
    const nodes = p.nodes || [];
    const edges = p.edges || [];
    this.cards.clear();
    this.edges = [];
    this.hoverKey = null;
    this.layoutDirty = false;
    this.flowSvg.innerHTML = '';
    this.flowSvg.style.display = 'none';
    if (this.flowColsEl) this.flowColsEl.style.display = 'none';
    this.flowCallers.innerHTML = '';
    this.flowHeroCol.innerHTML = '';
    this.flowRightSecs.innerHTML = '';
    if (this.flowLeftTitle) this.flowLeftTitle.textContent = '';
    if (this.flowRightTitle) this.flowRightTitle.textContent = '';

    const modeTitle = p.mode === 'entry' ? '追到最近入口' : (p.mode === 'ffi' ? '追到 FFI 边界' : '最短调用路径');
    const modeSub = p.mode === 'entry'
      ? '反向最近入口（按真实调用方向展示）'
      : (p.mode === 'ffi' ? '正向最近 FFI 边界' : '沿真实 CALLS 出边最短路径');

    const parts = [];
    nodes.forEach((n, i) => {
      const id = n.id;
      const label = n.label || n.name || id;
      const loc = n.file ? `${n.file}${n.line ? ':' + n.line : ''}` : '外部符号';
      let tag = i > 0 && i < nodes.length - 1 ? `第 ${i} 跳` : '起点 A';
      if (i === 0) tag = p.mode === 'entry' ? '入口' : '起点 A';
      else if (i === nodes.length - 1) tag = p.mode === 'entry' ? '当前焦点' : (p.mode === 'ffi' ? 'FFI 边界' : '终点 B');
      else if (n.ffi) tag = `第 ${i} 跳 · FFI`;
      const cls = ['chain-node'];
      if (i === 0) cls.push('cn-start');
      if (i === nodes.length - 1) cls.push('cn-end');
      if (p.mode === 'entry' && i === 0) cls.push('cn-entry');
      if (p.mode === 'ffi' && i === nodes.length - 1) cls.push('cn-ffi');
      const ckey = `chain:${i}`;
      parts.push(`<button type="button" class="${cls.join(' ')}" data-chain-idx="${i}" data-nodeid="${escapeHtml(id)}" title="${escapeHtml(label + '\n' + loc)}">
        <div class="cn-tag">${escapeHtml(tag)}</div>
        <div class="cn-name">${escapeHtml(label)}</div>
        <div class="cn-file">${escapeHtml(loc)}</div>
      </button>`);
      if (i < nodes.length - 1) {
        let e = edges[i];
        if (!e || e.source !== id || e.target !== nodes[i + 1].id) {
          e = edges.find(ed => ed && ed.source === id && ed.target === nodes[i + 1].id) || null;
        }
        const conf = e && typeof e.confidence === 'number' ? `${Math.round(e.confidence * 100)}%` : '';
        const reason = e ? (e.reason || 'calls') : '';
        parts.push(`<div class="chain-step-arrow" title="${escapeHtml(`真实 CALLS · ${conf}${conf ? ' · ' : ''}${reason}`)}">
          <span class="csa-meta">${escapeHtml(conf || 'CALLS')}</span>
          <span class="csa-line">→</span>
        </div>`);
      }
    });

    this.chainWrap.innerHTML = `
      <div class="flow-chain-head">
        <div class="fch-left">
          <div class="fch-title">${escapeHtml(modeTitle)}<span class="fch-hop">${edges.length} 跳 · ${nodes.length} 个节点</span></div>
          <div class="fch-sub">${escapeHtml(modeSub)} · 悬停箭头查看置信度与原因，Tab 切回星环查看连续光轨</div>
        </div>
        <div class="flow-chain-ops">
          ${this._pathOpsHtml()}
          <button type="button" class="flow-op-link muted" data-path-op="clear-path" title="清除当前链路并返回普通三列调用流向">清除链路</button>
        </div>
      </div>
      <div class="flow-chain-scroll">
        <div class="flow-chain-track">${parts.join('')}</div>
      </div>`;
    this.chainWrap.style.display = 'flex';

    nodes.forEach((n, i) => {
      const el = this.chainWrap.querySelector(`[data-chain-idx="${i}"]`);
      const label = n.label || n.name || n.id;
      this.cards.set(`chain:${i}`, {
        key: `chain:${i}`, el, otherId: n.id, side: 'chain', cat: 'confirmed',
        name: label, fileLine: n.file ? `${n.file}${n.line ? ':' + n.line : ''}` : ''
      });
    });
    this.btnRetarget.classList.remove('show');
  }

  /** 依据最新真实 analysis 重建三列卡片与 SVG 连线 */
  update(analysis) {
    this.analysis = analysis;
    this.cards.clear();
    this.edges = [];
    this.selectedKey = null;
    this.hoverKey = null;
    this.btnRetarget.classList.remove('show');

    if (this.path && Array.isArray(this.path.nodes) && this.path.nodes.length) {
      this._renderChain();
      return;
    }

    if (this.chainWrap) {
      this.chainWrap.style.display = 'none';
      this.chainWrap.innerHTML = '';
    }
    if (this.flowColsEl) this.flowColsEl.style.display = '';
    this.flowSvg.style.display = '';

    if (!analysis) {
      this.flowCallers.innerHTML = '<div class="cl-empty">暂无焦点符号。</div>';
      this.flowHeroCol.innerHTML = '';
      this.flowRightSecs.innerHTML = '';
      this.flowSvg.innerHTML = '';
      return;
    }

    const { focal, inItems, outItems, metrics } = analysis;
    if (this.flowLeftTitle) {
      this.flowLeftTitle.innerHTML = `上游 · 谁调了它<span class="cnt">${inItems.length}</span>`;
    }
    if (this.flowRightTitle) {
      this.flowRightTitle.innerHTML = `下游 · 依赖与测试<span class="cnt">${outItems.length}</span>`;
    }

    // 1) 左列：真实上游调用方
    const inSlice = inItems.slice(0, 7);
    this.flowCallers.innerHTML = inSlice.map((it, i) => this._cardHtml(it, `in:${i}`, false)).join('');
    if (!inSlice.length) {
      this.flowCallers.innerHTML = `<div class="flow-empty-note">${focal.inGraph ? '图谱中未解析到调用此符号的上游边。' : '该符号未包含在 graph 展开节点中。'}</div>`;
    } else if (inItems.length > inSlice.length) {
      const more = document.createElement('button');
      more.type = 'button';
      more.className = 'flow-more-btn';
      more.textContent = `+ 其余 ${inItems.length - inSlice.length} 项见右侧「上游调用」→`;
      more.addEventListener('click', () => this.onShowMore('in'));
      this.flowCallers.appendChild(more);
    }
    inSlice.forEach((it, i) => {
      const key = `in:${i}`;
      const el = this.flowCallers.querySelector(`[data-fkey="${key}"]`);
      this._registerCard(key, el, it, 'left', it.category, it.otherId);
    });

    // 2) 中列：当前选中符号真实档案（绝不伪造 diff 行），下方挂无框路径追踪文字操作
    this.flowHeroCol.innerHTML = this._heroHtml(analysis);
    const opsDiv = document.createElement('div');
    opsDiv.className = 'flow-path-ops';
    opsDiv.innerHTML = this._pathOpsHtml();
    this.flowHeroCol.appendChild(opsDiv);
    const heroEl = this.flowHeroCol.querySelector('#flowHeroCard');
    this.cards.set('hero:0', { key: 'hero:0', el: heroEl, isHero: true, cat: 'all', name: focal.name, otherId: focal.id });
    if (heroEl) {
      heroEl.addEventListener('click', () => {
        this.selectedKey = null;
        this.updateFlowHighlight();
      });
    }

    // 3) 右列：下游依赖 / FFI 边界 / 关联测试
    const deps = outItems.filter(i => !i.isTest && !i.isFfi);
    const ffis = outItems.filter(i => i.isFfi && !i.isTest);
    const tests = outItems.filter(i => i.isTest);

    const secHtml = (cls, title, items, limit, keyPrefix, tagKind) => {
      if (!items.length) return '';
      const shown = items.slice(0, limit);
      const rest = items.length - shown.length;
      return `<div class="rsec ${cls}">
        <div class="rsec-head">${escapeHtml(title)}<span class="rsec-cnt">${items.length}</span></div>
        <div class="rsec-items">
          ${shown.map((it, i) => this._cardHtml(it, `${keyPrefix}:${i}`, true, tagKind)).join('')}
        </div>
        ${rest > 0 ? `<button type="button" class="flow-more-btn rsec-more" data-more="out">+ 其余 ${rest} 项见右侧「下游与测试」→</button>` : ''}
      </div>`;
    };

    const depTitle = focal.kind === 'file' ? '包含符号与下游' : '下游依赖';
    let rightHtml = '';
    rightHtml += secHtml('rsec-down', depTitle, deps, 5, 'dep');
    rightHtml += secHtml('rsec-ffi', '跨语言 / FFI 边界', ffis, 3, 'ffi');
    rightHtml += secHtml('rsec-test', '关联测试', tests, 4, 'test');
    if (!rightHtml) {
      rightHtml = `<div class="flow-empty-note">该符号在真实 graph 边集中无下游调用、导入或测试关联边。</div>`;
    }
    this.flowRightSecs.innerHTML = rightHtml;

    this.flowRightSecs.querySelectorAll('[data-more]').forEach(btn => {
      btn.addEventListener('click', (e) => {
        e.stopPropagation();
        this.onShowMore(btn.dataset.more || 'out');
      });
    });

    const bindGroup = (items, limit, prefix) => {
      items.slice(0, limit).forEach((it, i) => {
        const key = `${prefix}:${i}`;
        const el = this.flowRightSecs.querySelector(`[data-fkey="${key}"]`);
        this._registerCard(key, el, it, 'right', it.category, it.otherId);
      });
    };
    bindGroup(deps, 5, 'dep');
    bindGroup(ffis, 3, 'ffi');
    bindGroup(tests, 4, 'test');

    this._buildFlowSvg();
    this.layoutDirty = true;
    this.updateFlowHighlight();
    requestAnimationFrame(() => {
      if (this.active) this.layoutFlowSvgEdges();
    });
  }

  _cardHtml(it, key, small, tagKind) {
    const cand = it.category === 'candidate' && !it.reviewed;
    const loc = it.fileLine || '外部符号';
    const tagHtml = tagKind === 'test' ? '<span class="mini-tag mt-ok">测试</span>' : miniTagFor(it);
    const fullTitle = `${it.fullLabel || it.name}\n${it.fileLine}\n${it.reasonZh}${it.rawReason ? ` (${it.rawReason})` : ''}`;
    return `<button type="button" class="fnode ${small ? 'small ' : ''}${cand ? 'cand' : ''}" data-fkey="${key}" title="${escapeHtml(fullTitle)}">
      <div class="fnode-name">${escapeHtml(it.name)}</div>
      <div class="fnode-subrow"><span class="fnode-subpath" title="${escapeHtml(it.fileLine)}">${escapeHtml(loc)}</span>${tagHtml}</div>
      <div class="fnode-detail"><div>
        <div class="fnode-reason">${escapeHtml(it.fileLine)} · ${escapeHtml(it.reasonZh)}${it.confidence != null ? ` · ${Math.round(it.confidence * 100)}%` : ''}</div>
        ${it.rawReason ? `<div class="fnode-raw">${escapeHtml(it.edgeKind)} · ${escapeHtml(it.rawReason)}</div>` : ''}
      </div></div>
    </button>`;
  }

  _heroHtml(analysis) {
    const { focal, metrics, dcState } = analysis;
    const locText = focal.file
      ? `${focal.file}${focal.line ? ':' + focal.line : ''}${focal.endLine && focal.endLine !== focal.line ? '–' + focal.endLine : ''}`
      : '外部 / 标准库符号（无本地源文件路径）';

    let factHtml = '';
    const cs = analysis.focalChangeInfo;
    if (cs) {
      // 真实 Git 变更事实：改动类型、行区间、hunk 数、detect-changes 风险与调用方数（不编造代码行）
      const rangeText = cs.line != null
        ? `L${cs.line}${cs.lineEnd && cs.lineEnd !== cs.line ? '–L' + cs.lineEnd : ''}${cs.hunkCount ? ` · ${cs.hunkCount} 个改动块` : ''}`
        : (cs.hunkCount ? `${cs.hunkCount} 个改动块` : '见对应文件 diff');
      const riskText = dcState ? `${dcState.riskLabel}${cs.callerCount != null ? ` · ${cs.callerCount} 个调用方` : ''}` : '';
      factHtml = `
        <div class="fact-line"><span class="fl-lbl">Git 改动</span><span class="fl-val">${escapeHtml(cs.changeKindZh)} · ${escapeHtml(cs.changePartZh)}</span></div>
        <div class="fact-line"><span class="fl-lbl">行区间</span><span class="fl-val mono">${escapeHtml(rangeText)}</span></div>
        ${riskText ? `<div class="fact-line"><span class="fl-lbl">风险</span><span class="fl-val">${escapeHtml(riskText)}</span></div>` : ''}
        ${cs.changeParts && cs.changeParts.length ? `<div class="fact-raw" title="${escapeHtml(cs.changeParts.join(', '))}">分类编码：${escapeHtml(cs.changeParts.join(', '))}</div>` : ''}`;
    } else {
      const kindTxt = `${focal.kindLabel}${focal.visibility ? ' · ' + visLabel(focal.visibility) : ''}`;
      factHtml = `
        <div class="fact-line"><span class="fl-lbl">符号类型</span><span class="fl-val">${escapeHtml(kindTxt)}</span></div>
        <div class="fact-line"><span class="fl-lbl">真实位置</span><span class="fl-val mono" title="${escapeHtml(locText)}">${escapeHtml(locText)}</span></div>
        <div class="fact-line"><span class="fl-lbl">直接连接</span><span class="fl-val">上游 ${metrics.inCount} · 下游 ${metrics.outCount}</span></div>`;
    }

    let takeaway;
    if (!inItemsSafe(analysis) && !analysis.outItems.length) {
      takeaway = focal.inGraph
        ? '当前 graph 中无直接上下游边（可能存在未被静态解析的调用）。'
        : '该符号来自 explore 符号表，当前快照 graph 已截断未展开其边。';
    } else if (metrics.review > 0) {
      takeaway = `上游 ${metrics.inCount} 项、下游 ${metrics.outCount} 项；其中 ${metrics.review} 项低置信待人工核对。`;
    } else {
      takeaway = `上游 ${metrics.inCount} 项、下游 ${metrics.outCount} 项关联，涉及 ${metrics.files} 个外部文件。`;
    }

    return `<div class="hero-card fnode" data-fkey="hero:0" id="flowHeroCard">
      <div class="hero-sym">${codeHtml(focal.name)}</div>
      <div class="hero-file" title="${escapeHtml(locText)}">${escapeHtml(locText)}</div>
      <div class="fact-block">${factHtml}</div>
      <div class="hero-takeaway">${escapeHtml(takeaway)}</div>
    </div>`;
  }

  _registerCard(key, el, it, side, cat, otherId) {
    if (!el) return;
    const info = {
      key, el, otherId, side, cat,
      itemKey: it.key,
      name: it.name,
      catLabel: it.category,
      reasonZh: it.reasonZh,
      fileLine: it.fileLine
    };
    this.cards.set(key, info);
    el.addEventListener('mouseenter', () => { this.hoverKey = key; this.updateFlowHighlight(); });
    el.addEventListener('mouseleave', () => { this.hoverKey = null; this.updateFlowHighlight(); });
    el.addEventListener('click', (e) => {
      e.stopPropagation();
      this.selectedKey = this.selectedKey === key ? null : key;
      this.updateFlowHighlight();
      if (this.selectedKey === key && this.onPulseItem) {
        // 轻量同步当前行对应关系，不强制切回星环
        this.onPulseItem(it.key, it.otherId, false);
      }
    });
    el.addEventListener('dblclick', (e) => {
      e.stopPropagation();
      if (info.otherId) this.onRetarget(info.otherId, info.name);
    });
  }

  _buildFlowSvg() {
    const svg = this.flowSvg;
    svg.innerHTML = '';
    this.edges = [];
    const defs = document.createElementNS(SVG_NS, 'defs');
    defs.innerHTML = `
      <filter id="flowEdgeGlow" x="-20%" y="-20%" width="140%" height="140%">
        <feGaussianBlur stdDeviation="3" result="b"/>
        <feMerge><feMergeNode in="b"/><feMergeNode in="SourceGraphic"/></feMerge>
      </filter>`;
    svg.appendChild(defs);
    const gEdges = document.createElementNS(SVG_NS, 'g');
    const gPhotons = document.createElementNS(SVG_NS, 'g');
    svg.appendChild(gEdges);
    svg.appendChild(gPhotons);

    for (const [key, info] of this.cards.entries()) {
      if (key === 'hero:0') continue;
      const side = info.side;
      const path = document.createElementNS(SVG_NS, 'path');
      path.setAttribute('fill', 'none');
      path.setAttribute('stroke-linecap', 'round');
      gEdges.appendChild(path);
      const photon = document.createElementNS(SVG_NS, 'circle');
      photon.setAttribute('r', '2.5');
      gPhotons.appendChild(photon);
      this.edges.push({
        key, side, cat: info.cat,
        el: path, photon, pts: null,
        speed: 0.24 + (this.edges.length % 5) * 0.04,
        phase: (this.edges.length * 0.19) % 1
      });
    }
    if (this.active) this.layoutFlowSvgEdges();
  }

  layoutFlowSvgEdges() {
    if (this.path) { this.layoutDirty = false; return; }
    const sr = this.flowStage.getBoundingClientRect();
    const W = sr.width, H = sr.height;
    if (W < 10 || H < 10) return;
    this.flowSvg.setAttribute('viewBox', `0 0 ${W} ${H}`);
    const heroEl = this.cards.get('hero:0')?.el;
    if (!heroEl) return;
    const hr = heroEl.getBoundingClientRect();
    const hx0 = hr.left - sr.left, hx1 = hr.right - sr.left;
    const heroTop = hr.top - sr.top, heroH = hr.height;

    const leftEdges = this.edges.filter(e => e.side === 'left');
    const rightEdges = this.edges.filter(e => e.side === 'right');

    leftEdges.forEach((e, idx) => {
      const el = this.cards.get(e.key)?.el;
      if (!el) return;
      const r = el.getBoundingClientRect();
      const x1 = r.right - sr.left, y1 = r.top - sr.top + r.height / 2;
      const y2 = heroTop + heroH * ((idx + 1) / (leftEdges.length + 1));
      const x2 = hx0;
      const dx = Math.max(20, (x2 - x1) * 0.45);
      e.pts = [x1, y1, x1 + dx, y1, x2 - dx, y2, x2, y2];
      e.el.setAttribute('d', `M${x1},${y1} C${x1 + dx},${y1} ${x2 - dx},${y2} ${x2},${y2}`);
    });
    rightEdges.forEach((e, idx) => {
      const el = this.cards.get(e.key)?.el;
      if (!el) return;
      const r = el.getBoundingClientRect();
      const x2 = r.left - sr.left, y2 = r.top - sr.top + r.height / 2;
      const x1 = hx1;
      const y1 = heroTop + heroH * ((idx + 1) / (rightEdges.length + 1));
      const dx = Math.max(20, (x2 - x1) * 0.45);
      e.pts = [x1, y1, x1 + dx, y1, x2 - dx, y2, x2, y2];
      e.el.setAttribute('d', `M${x1},${y1} C${x1 + dx},${y1} ${x2 - dx},${y2} ${x2},${y2}`);
    });
    this.layoutDirty = false;
    this._applyEdgeStyles();
  }

  _applyEdgeStyles() {
    const activeKey = this.hoverKey || this.selectedKey;
    for (const e of this.edges) {
      const info = this.cards.get(e.key);
      const reviewed = info && info.reviewed;
      let stroke = e.cat === 'confirmed' ? '#e2f5ff' : (e.cat === 'candidate' ? (reviewed ? '#34d399' : '#fbbf24') : (info && info.alert ? '#ff4d6d' : '#2dd4bf'));
      let width = 1.4;
      let opacity = e.cat === 'candidate' && !reviewed ? 0.76 : 0.66;
      const dash = e.cat === 'candidate' && !reviewed ? '5 5' : '';
      if (!edgeMatchesFilter(e.cat, this.filter)) { opacity = 0.07; width = 1; }
      if (activeKey) {
        if (e.key === activeKey) { opacity = 1; width = 2.4; }
        else { opacity = 0.08; }
      }
      e.el.setAttribute('stroke', stroke);
      e.el.setAttribute('stroke-width', width.toFixed(1));
      e.el.setAttribute('stroke-opacity', opacity.toFixed(3));
      if (dash) e.el.setAttribute('stroke-dasharray', dash); else e.el.removeAttribute('stroke-dasharray');
      e.el.setAttribute('filter', activeKey && e.key === activeKey ? 'url(#flowEdgeGlow)' : '');
      e.photon.setAttribute('fill', stroke);
      e.photon.setAttribute('opacity', opacity > 0.2 ? '0.95' : '0');
    }
  }

  updateFlowHighlight() {
    if (this.path) {
      for (const [k, info] of this.cards.entries()) {
        if (info.el) info.el.classList.toggle('sel', k === this.selectedKey);
      }
      return;
    }
    const activeKey = this.hoverKey || this.selectedKey;
    for (const [key, info] of this.cards.entries()) {
      if (!info.el) continue;
      info.el.classList.toggle('sel', key === this.selectedKey || key === this.hoverKey);
      const dimBySel = activeKey && key !== activeKey && key !== 'hero:0';
      const dimByFilter = !edgeMatchesFilter(info.cat, this.filter);
      info.el.classList.toggle('dim', !!(dimBySel || dimByFilter));
    }
    this._applyEdgeStyles();

    const info = this.selectedKey ? this.cards.get(this.selectedKey) : null;
    if (info && !info.isHero && info.otherId) {
      this.btnRetarget.textContent = `设为当前焦点：${info.name.length > 20 ? info.name.slice(0, 20) + '…' : info.name} →`;
      this.btnRetarget.title = `把 ${info.name}（${info.fileLine}）设为当前焦点`;
      this.btnRetarget.classList.add('show');
    } else {
      this.btnRetarget.classList.remove('show');
    }
    this.layoutDirty = true;
  }

  /** 标记某 itemKey 已在核对清单勾选：同步下游卡片徽标与连线转绿 */
  markReviewed(itemKey, reviewed) {
    for (const [key, info] of this.cards.entries()) {
      if (info.itemKey === itemKey && info.el) {
        info.reviewed = reviewed;
        info.el.classList.toggle('is-reviewed', reviewed);
        const tag = info.el.querySelector('.mini-tag');
        if (tag && info.cat === 'candidate') {
          tag.className = 'mini-tag ' + (reviewed ? 'mt-ok' : 'mt-cand');
          tag.textContent = reviewed ? '已核对' : '待核对';
        }
      }
    }
    this._applyEdgeStyles();
  }

  highlightItemKey(itemKey, pulseOnly) {
    for (const [key, info] of this.cards.entries()) {
      if (info.itemKey === itemKey && info.el) {
        info.el.classList.add('sel');
        this.selectedKey = key;
        break;
      }
    }
    this.updateFlowHighlight();
  }

  _animatePhotons() {
    for (const e of this.edges) {
      if (!e.pts) continue;
      const t = (this.time * e.speed + e.phase) % 1;
      const mt = 1 - t, c = e.pts;
      const x = mt * mt * mt * c[0] + 3 * mt * mt * t * c[2] + 3 * mt * t * t * c[4] + t * t * t * c[6];
      const y = mt * mt * mt * c[1] + 3 * mt * mt * t * c[3] + 3 * mt * t * t * c[5] + t * t * t * c[7];
      e.photon.setAttribute('cx', x.toFixed(1));
      e.photon.setAttribute('cy', y.toFixed(1));
    }
  }

  getDebug() {
    if (this.path) {
      return {
        chainActive: true,
        chainMode: this.path.mode || null,
        chainNodeIds: (this.path.nodes || []).map(n => n.id),
        chainHopCount: (this.path.edges || []).length,
        picking: this.picking,
        cardCount: 0,
        edgeCount: 0,
        selectedKey: this.selectedKey,
        leftNames: [],
        rightNames: []
      };
    }
    return {
      chainActive: false,
      chainMode: null,
      chainNodeIds: [],
      chainHopCount: 0,
      picking: this.picking,
      cardCount: this.cards.size - 1,
      edgeCount: this.edges.length,
      selectedKey: this.selectedKey,
      leftNames: [...this.cards.entries()].filter(([k]) => k.startsWith('in:')).map(([, v]) => v.name),
      rightNames: [...this.cards.entries()].filter(([k]) => !k.startsWith('in:') && k !== 'hero:0').map(([, v]) => v.name)
    };
  }
}

function inItemsSafe(analysis) {
  return analysis.inItems && analysis.inItems.length;
}
