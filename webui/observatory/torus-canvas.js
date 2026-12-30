/**
 * torus-canvas.js — 高帧率 HiDPI 三维发光星环渲染器（Track 2 沉浸升级）
 *
 * 视觉与交互：
 * - 无几何参考圆环的有机发光星云 + 外晕流线 + 三维枢纽浮雕（log1p(degree)*6.5，上限 +28）；
 * - 全仓 180~240 条真实跨模块环境星丛连线（按扇区颜色分批渲染，预缓存三维控制点）+ 40~55 颗慢速漂移微光子；
 * - 100% 星对星三维拱弧 1-hop 光束：srcIdx 严格为焦点实体星、dstIdx 严格为目标真实符号实体星；
 *   CONTEXT_SLOTS=160 动态星槽保证焦点 + 48 个 1-hop + 36 个 2-hop 节点均拥有专属实体星；
 * - 2-hop 间接波及级联细丝（0.85px / 0.36 alpha，从 1-hop 命中星辐射到 2-hop 目标星）+ 650ms 三维雷达扫描环；
 * - 悬浮毛玻璃抽屉联动：drawerOpen 时 projCX 在 W*0.50 与 W*0.41 间平滑 lerp，焦点引线抽屉开时退化为 45° 短刻度；
 * - 双击模块路牌或星体电影级飞入缩放（zoom=1.88、扇区平滑转向正前、非目标扇区 alpha 缓降到 0.26），Esc 拉回全景；
 * - document.hidden 时暂停 rAF 渲染工作，兼容 3,200 真实星 + 240 环境弦 + 48 一跳 + 36 二跳 60FPS。
 */

import {
  MAX_STARS, CONTEXT_SLOTS, R_MAJOR, R_MINOR,
  computeStarPlacementForNode,
  hashStr, mulberry32, mixRgb, lerp, clamp, wrapAngle, escapeHtml
} from './snapshot-adapter.js';

const TAU = Math.PI * 2;
const FOV = 980;
const PAL_N = 10;
const ALPHA_LEVELS = 16;
const RADAR_DURATION_MS = 650;
const catKey = (c) => (c === 0 ? 'confirmed' : (c === 1 ? 'candidate' : 'boundary'));

/** 将 #rrggbb 转为聚光分层点/边样式；非 hex 返回 null 走默认 tone */
function hexToSpotStyle(hex) {
  const m = /^#([0-9a-f]{6})$/i.exec(String(hex || '').trim());
  if (!m) return null;
  const n = parseInt(m[1], 16);
  const r = (n >> 16) & 255, g = (n >> 8) & 255, b = n & 255;
  const dr = Math.round(r * 0.35 + 255 * 0.65), dg = Math.round(g * 0.35 + 255 * 0.65), db = Math.round(b * 0.35 + 255 * 0.65);
  return {
    core: `rgba(${r},${g},${b},0.96)`,
    glow: `rgba(${r},${g},${b},0.24)`,
    dot: `rgb(${dr},${dg},${db})`,
    ring: `rgba(${r},${g},${b},0.80)`
  };
}

export class TorusCanvas {
  constructor(opts) {
    this.canvas = opts.canvas;
    this.ctx = this.canvas.getContext('2d');
    this.stage = opts.stage;
    this.roadsignLayer = opts.roadsignLayer;
    this.canvasTip = opts.canvasTip;
    this.tacticalCard = opts.tacticalCard;
    this.torusControls = opts.torusControls;
    this.legendBar = opts.legendBar;
    this.flyinPill = opts.flyinPill || null;

    this.onSelectNode = opts.onSelectNode || (() => {});
    this.onSelectSector = opts.onSelectSector || (() => {});
    this.onOpenModules = opts.onOpenModules || (() => {});
    this.onFlyIn = opts.onFlyIn || (() => {});

    this.model = null;
    this.sectors = [];
    this.starPlan = null;
    this.visible = true;

    // 粒子池（上限固定 MAX_STARS = 4000）
    this.N = MAX_STARS;
    this.P = {
      x: new Float32Array(this.N), y: new Float32Array(this.N), z: new Float32Array(this.N),
      sx: new Float32Array(this.N), sy: new Float32Array(this.N), depth: new Float32Array(this.N),
      alpha: new Float32Array(this.N), size: new Float32Array(this.N), u: new Float32Array(this.N),
      sector: new Uint8Array(this.N), hub: new Uint8Array(this.N), active: new Uint8Array(this.N),
      ambient: new Uint8Array(this.N), palK: new Uint8Array(this.N),
      relief: new Float32Array(this.N), deg: new Float32Array(this.N), depW: new Float32Array(this.N),
      cr: new Uint8Array(this.N), cg: new Uint8Array(this.N), cb: new Uint8Array(this.N),
      nodeId: new Array(this.N).fill(null)
    };
    this.orderIdx = new Uint32Array(this.N);
    this.starIndexByNodeId = new Map();
    this.contextSlotStart = 0;
    this.activeCount = 0;
    this.pBuckets = [];
    this.colorLut = [];
    this._secDim = new Float32Array(16);

    this.corona = [];
    this.dust = [];
    const dr = mulberry32(777);
    for (let i = 0; i < 150; i++) {
      this.dust.push({ x: dr(), y: dr(), r: 0.4 + dr() * 0.9, a: 0.05 + dr() * 0.13, ph: dr() * TAU });
    }

    // 全仓环境星丛网络（预缓存三维贝塞尔控制点）
    this.ambientWeb = [];
    this.ambientBuckets = [];
    this.ambientPhotons = [];
    this._ambScreen = new Float32Array(0);

    this.roadsignEls = [];
    this.rays = [];
    this.spotlight = null;
    this.curveCache = [];
    this.curveEndCache = [];
    this.hop2Rays = [];
    this.hop2CurveCache = [];
    this.focalPartIdx = -1;
    this.focalNode = null;
    this.boundaryAlert = false;
    this.riskLevel = 'low';
    this.drawerOpen = false;
    this._cxRatio = 0.50;
    this._panX = 0;
    this._panY = 0;
    this.targetPanX = 0;
    this.targetPanY = 0;
    this.flyInLabel = '';
    this.flyInNodeId = null;
    this.radarEmitCount = 0;
    this._frameCount = 0;
    this._lastFrameMs = 0;

    this.view = {
      yaw: -0.22, targetYaw: -0.22,
      pitch: 0.68, targetPitch: 0.68,
      roll: -0.10,
      zoom: 1.0, targetZoom: 1.0,
      autoSpin: true,
      spinHoldUntil: 0,
      time: 0,
      filter: 'all',
      selectedSector: 0,
      flyInSector: -1,
      radarStart: -100000,
      hoverP: -1,
      hoverRay: -1,
      pulseRay: -1,
      pulseStart: 0,
      burstStart: performance.now()
    };

    this.stageW = 900;
    this.stageH = 660;
    this.projCX = 450;
    this.projCY = 300;
    this.projScale = 1.5;
    this.cosY = 1; this.sinY = 0; this.cosP = 1; this.sinP = 0; this.cosR = 1; this.sinR = 0;
    this._tmp3 = [0, 0, 0];
    this._projA = [0, 0, 0, 0];
    this._projB = [0, 0, 0, 0];

    this._running = false;
    this._lastFrame = performance.now();
    this._bindMouse();
  }

  start() {
    if (this._running) return;
    this._running = true;
    this._lastFrame = performance.now();
    const loop = (now) => {
      if (!this._running) return;
      const dt = Math.min(0.05, Math.max(0.001, (now - this._lastFrame) / 1000));
      this._lastFrame = now;
      // 后台标签页暂停全部三维计算与绘制，恢复时无时间跳跃
      if (!document.hidden) this._tick(now, dt);
      requestAnimationFrame(loop);
    };
    requestAnimationFrame(loop);
  }

  stop() { this._running = false; }

  setVisible(v) {
    this.visible = !!v;
    if (!this.visible) this.hideTip();
  }

  setAutoSpin(on) { this.view.autoSpin = !!on; }
  getAutoSpin() { return this.view.autoSpin; }

  setFilter(f) { this.view.filter = f || 'all'; }

  setDrawerOpen(open) {
    this.drawerOpen = !!open;
  }

  _projScaleFor(zoom, w = this.stageW, h = this.stageH) {
    return Math.min(w / 500, h / 505) * zoom * 1.04;
  }

  setData(model, starPlan) {
    this.model = model;
    this.starPlan = starPlan;
    this.sectors = model.sectors || [];
    const S = this.sectors.length;
    const P = this.P;

    // 清空粒子池与上下文光束状态
    P.active.fill(0);
    P.ambient.fill(0);
    P.hub.fill(0);
    P.size.fill(0);
    P.relief.fill(0);
    P.deg.fill(0);
    this.P.nodeId.fill(null);
    this.starIndexByNodeId.clear();
    this.rays = [];
    this.spotlight = null;
    this.curveCache = [];
    this.curveEndCache = [];
    this.hop2Rays = [];
    this.hop2CurveCache = [];
    this.ambientWeb = [];
    this.ambientBuckets = [];
    this.ambientPhotons = [];
    this._ambScreen = new Float32Array(0);
    this._secDim = new Float32Array(Math.max(16, S)).fill(1);
    this.focalPartIdx = -1;
    this.focalNode = null;

    // 构建按扇区数量自适应的颜色查找表
    this.colorLut = [];
    this.pBuckets = [];
    for (let s = 0; s < S; s++) {
      const sec = this.sectors[s];
      const secLut = [];
      this.pBuckets[s] = [];
      for (let k = 0; k < PAL_N; k++) {
        const c = mixRgb(sec.rgb0, sec.rgb1, k / (PAL_N - 1));
        secLut[k] = [];
        this.pBuckets[s][k] = [];
        for (let a = 0; a <= ALPHA_LEVELS; a++) {
          secLut[k][a] = `rgba(${c[0]},${c[1]},${c[2]},${(a / ALPHA_LEVELS).toFixed(3)})`;
          this.pBuckets[s][k][a] = [];
        }
      }
      this.colorLut[s] = secLut;
    }

    const writeStar = (i, st) => {
      const sec = this.sectors[st.sector] || this.sectors[0];
      P.x[i] = st.x; P.y[i] = st.y; P.z[i] = st.z;
      P.u[i] = st.u; P.size[i] = st.size;
      P.sector[i] = st.sector; P.hub[i] = st.hub ? 1 : 0;
      P.active[i] = 1;
      P.ambient[i] = st.isAmbient ? 1 : 0;
      P.relief[i] = st.relief || 0;
      P.depW[i] = st.depWeight || 0;
      P.deg[i] = st.degree != null ? st.degree : 0;
      const mixT = st.mixT == null ? 0.5 : st.mixT;
      P.palK[i] = Math.round(mixT * (PAL_N - 1));
      const c = mixRgb(sec.rgb0, sec.rgb1, mixT);
      P.cr[i] = c[0]; P.cg[i] = c[1]; P.cb[i] = c[2];
      P.nodeId[i] = st.nodeId || null;
    };

    let idx = 0;
    for (const st of starPlan.realStars) {
      if (idx >= MAX_STARS - CONTEXT_SLOTS) break;
      writeStar(idx, st);
      if (st.nodeId && !this.starIndexByNodeId.has(st.nodeId)) this.starIndexByNodeId.set(st.nodeId, idx);
      idx++;
    }
    for (const st of starPlan.ambientStars) {
      if (idx >= MAX_STARS - CONTEXT_SLOTS) break;
      writeStar(idx, st);
      idx++;
    }
    this.contextSlotStart = idx;
    let maxInit = 0;
    for (let i = 0; i < this.contextSlotStart; i++) if (P.active[i]) maxInit = i + 1;
    this.activeCount = maxInit;

    // 外晕放射流线（有机星云 corona，替代硬几何圆环）
    this.corona = [];
    if (S) {
      const perSec = Math.max(60, Math.floor(920 / S));
      const crnd = mulberry32(8842);
      for (let s = 0; s < S; s++) {
        const sec = this.sectors[s];
        for (let i = 0; i < perSec; i++) {
          const u = lerp(sec.uStart - 0.035, sec.uEnd + 0.035, crnd());
          const v = (crnd() - 0.5) * 1.5;
          const rr = R_MINOR * (0.88 + crnd() * 0.28);
          const rad = R_MAJOR + rr * Math.cos(v);
          const yBase = rr * Math.sin(v) + crnd() * 12;
          const len = 10 + Math.pow(crnd(), 2.2) * 64;
          this.corona.push({
            s, x0: rad * Math.cos(u), y0: yBase, z0: rad * Math.sin(u),
            dx: Math.cos(u) * len, dz: Math.sin(u) * len, dy: (crnd() - 0.35) * len * 0.36
          });
        }
      }
    }

    // 构建全仓环境星丛连线（只连接静态池里真实存在的实体星，预缓存 3D 控制点，绝不虚构边）
    this._buildAmbientWeb(model.ambientChords || []);

    // 动态生成无框模块路牌 DOM（短标签 + 依赖微读数 / 折叠桶可展开入口）
    this.roadsignLayer.innerHTML = '';
    this.roadsignEls = this.sectors.map((sec, s) => {
      const el = document.createElement('div');
      el.className = sec.isOther ? 'roadsign roadsign-other' : 'roadsign';
      el.dataset.sector = String(s);
      const fullLbl = sec.fullLabel || sec.label;
      const shortLbl = sec.shortLabel || sec.label;
      el.dataset.shortLabel = shortLbl;
      el.dataset.fullLabel = fullLbl;
      el.dataset.depWeight = String(sec.depWeight || 0);
      el.dataset.depTotal = String(sec.transitiveDependents || 0);
      const depN = sec.transitiveDependents || 0, depX = sec.directDependents || 0, depY = Math.max(0, depN - depX);
      const symTotal = sec.fullSymbols != null ? sec.fullSymbols : sec.count;
      const depTip = depN > 0 ? `\n被 ${depN} 个模块/项目依赖（直接 ${depX} · 间接 ${depY}）` : '';
      if (sec.isOther) {
        const hiddenCnt = Array.isArray(sec.hiddenModules) ? sec.hiddenModules.length : 0;
        el.title = `${fullLbl}（折叠了 ${hiddenCnt} 个模块 · 共 ${symTotal} 符号）\n单击展开完整模块清单，可切换排序或置顶到主星环`;
        el.innerHTML = `<span class="rs-dot" style="background:${sec.c0};color:${sec.c0};"></span><span class="rs-name">${escapeHtml(shortLbl)}</span><span class="rs-meta rs-expand">展开</span><span class="rs-underline" style="background:${sec.c0};"></span>`;
        el.addEventListener('click', () => {
          if (this.view.flyInSector >= 0) this.exitFlyIn(true);
          this.onOpenModules(sec);
        });
      } else {
        const depLabel = depN > 0
          ? (depX > 0 && depX !== depN ? `直${depX} · 总${depN}` : `${depN} 依赖`)
          : '';
        const topCls = (s === 0 && depN > 0 && !sec.pinned) ? ' is-top' : '';
        const metaHtml = depLabel
          ? `<span class="rs-meta${topCls}">${depLabel}</span>`
          : (sec.pinned ? '<span class="rs-meta rs-pinned">置顶</span>' : '');
        el.title = `${fullLbl}（${symTotal} 符号${sec.fullFiles ? ' · ' + sec.fullFiles + ' 文件' : ''}）${depTip}\n单击聚焦该模块 · 双击飞入该代码邻域`;
        el.innerHTML = `<span class="rs-dot" style="background:${sec.c0};color:${sec.c0};"></span><span class="rs-name">${escapeHtml(shortLbl)}</span>${metaHtml}<span class="rs-underline" style="background:${sec.c0};"></span>`;
        el.addEventListener('click', () => {
          if (this.view.flyInSector >= 0) this.exitFlyIn(true);
          this.focusSector(s);
        });
        el.addEventListener('dblclick', (ev) => {
          ev.preventDefault();
          ev.stopPropagation();
          this.flyInToSector(s);
        });
      }
      this.roadsignLayer.appendChild(el);
      return el;
    });
    this.view.selectedSector = 0;
    this.view.flyInSector = -1;
    this.view.pulseRay = -1;
    this.view.hoverP = -1;
    this.view.hoverRay = -1;
    this.targetPanX = 0; this.targetPanY = 0;
  }

  /** 构建环境星丛网络与 40–55 颗微光子（仅真实边、双端均绑定真实静态星） */
  _buildAmbientWeb(chords) {
    const P = this.P;
    this.ambientWeb = [];
    this.ambientBuckets = this.sectors.map(() => []);
    const seen = new Set();

    for (const ch of chords) {
      if (this.ambientWeb.length >= 240) break;
      if (!ch || !ch.sourceId || !ch.targetId || ch.sourceId === ch.targetId) continue;
      const aIdx = this.starIndexByNodeId.get(ch.sourceId);
      const bIdx = this.starIndexByNodeId.get(ch.targetId);
      if (aIdx == null || bIdx == null || !P.active[aIdx] || !P.active[bIdx]) continue;
      if (P.ambient[aIdx] || P.ambient[bIdx]) continue;
      const pairKey = aIdx < bIdx ? `${aIdx}:${bIdx}` : `${bIdx}:${aIdx}`;
      if (seen.has(pairKey)) continue;
      seen.add(pairKey);

      const ax = P.x[aIdx], ay = P.y[aIdx], az = P.z[aIdx];
      const bx = P.x[bIdx], by = P.y[bIdx], bz = P.z[bIdx];
      const dx = bx - ax, dy = by - ay, dz = bz - az;
      const dist = Math.hypot(dx, dy, dz) || 1;
      const rnd = mulberry32(hashStr('ambweb:' + ch.sourceId + '>' + ch.targetId));
      const lenXZ = Math.hypot(dx, dz) || 1;
      const nx = -dz / lenXZ, nz = dx / lenXZ;
      const arch = 18 + dist * 0.28 + rnd() * 16;
      const pull = dist > 155 ? 0.86 : 0.98;
      const swirl = (rnd() - 0.5) * 26;
      const s = ch.sector != null && this.sectors[ch.sector] ? ch.sector : P.sector[aIdx];

      const webIdx = this.ambientWeb.length;
      this.ambientWeb.push({
        aIdx, bIdx, sector: s,
        c1x: lerp(ax, bx, 0.27) * pull + nx * swirl,
        c1y: lerp(ay, by, 0.27) + arch * 0.88,
        c1z: lerp(az, bz, 0.27) * pull + nz * swirl,
        c2x: lerp(ax, bx, 0.73) * pull + nx * swirl * 0.65,
        c2y: lerp(ay, by, 0.73) + arch * 0.90,
        c2z: lerp(az, bz, 0.73) * pull + nz * swirl * 0.65
      });
      if (!this.ambientBuckets[s]) this.ambientBuckets[s] = [];
      this.ambientBuckets[s].push(webIdx);
    }

    this._ambScreen = new Float32Array(this.ambientWeb.length * 8);
    const count = this.ambientWeb.length;
    const photonCount = count >= 40 ? Math.min(55, Math.max(40, Math.round(count * 0.2))) : count;
    const rnd = mulberry32(30211);
    this.ambientPhotons = [];
    for (let i = 0; i < photonCount; i++) {
      this.ambientPhotons.push({
        webIdx: Math.floor((i * count) / photonCount),
        speed: 0.075 + rnd() * 0.10,
        phase: rnd()
      });
    }
  }

  /** 确保指定真实节点 id 在粒子池中拥有专属实体星；不在静态池时使用受保护上下文星槽 */
  _ensureNodeStar(nodeId, fallbackNodeObj, protectedIds) {
    if (!nodeId) return -1;
    const P = this.P;
    const existing = this.starIndexByNodeId.get(nodeId);
    if (existing != null && P.active[existing] && P.nodeId[existing] === nodeId) return existing;

    let chosen = -1;
    for (let k = 0; k < CONTEXT_SLOTS; k++) {
      const idx = this.contextSlotStart + k;
      if (idx >= this.N) break;
      if (!P.active[idx]) { chosen = idx; break; }
    }
    if (chosen < 0) {
      const spIds = this.spotlight ? this.spotlight.protectedIds : null;
      for (let k = 0; k < CONTEXT_SLOTS; k++) {
        const idx = this.contextSlotStart + k;
        if (idx >= this.N) break;
        const occ = P.nodeId[idx];
        // 聚光受保护星点与普通焦点受保护星点都不允许被抢占，保护 allStarToStar 与聚光真实端点
        if (!occ || (!protectedIds.has(occ) && (!spIds || !spIds.has(occ)))) { chosen = idx; break; }
      }
    }
    if (chosen < 0) return -1;

    const nodeRec = (fallbackNodeObj && fallbackNodeObj.id === nodeId)
      ? fallbackNodeObj
      : (this.model.nodesById.get(nodeId) || null);
    if (!nodeRec) return -1; // 绝不渲染不属于真实快照/服务端返回数据的星

    const st = computeStarPlacementForNode(this.model, nodeRec);
    const sec = this.sectors[st.sector] || this.sectors[0];
    const oldOcc = P.nodeId[chosen];
    if (oldOcc && oldOcc !== nodeId) this.starIndexByNodeId.delete(oldOcc);

    P.x[chosen] = st.x; P.y[chosen] = st.y; P.z[chosen] = st.z;
    P.u[chosen] = st.u; P.size[chosen] = st.size;
    P.sector[chosen] = st.sector; P.hub[chosen] = 1;
    P.active[chosen] = 1; P.ambient[chosen] = 0;
    P.relief[chosen] = st.relief || 0;
    P.depW[chosen] = st.depWeight || 0;
    P.deg[chosen] = st.degree != null ? st.degree : 0;
    P.palK[chosen] = Math.round(st.mixT * (PAL_N - 1));
    const c = mixRgb(sec.rgb0, sec.rgb1, st.mixT);
    P.cr[chosen] = c[0]; P.cg[chosen] = c[1]; P.cb[chosen] = c[2];
    P.nodeId[chosen] = nodeId;
    this.starIndexByNodeId.set(nodeId, chosen);
    return chosen;
  }

  _recomputeActiveCount() {
    const P = this.P;
    let maxActive = 0;
    for (let i = 0; i < this.N; i++) {
      if (P.active[i]) maxActive = i + 1;
    }
    this.activeCount = maxActive;
  }

  /**
   * 设置当前真实焦点与真实三维光束（chords 为 1-hop 直接邻居，hop2Chords 为 2-hop 间接波及）
   * 注意：this.rays 始终保持纯 1-hop（srcIdx === focalPartIdx），保证 allStarToStar 铁律；
   *       2-hop 细丝独立存放于 this.hop2Rays，从 viaId 对应的 1-hop 星辐射到 2-hop 目标星。
   */
  setFocus({ focalNode, chords, hop2Chords = [], boundaryAlert = false, riskLevel = 'low', animateCamera = true }) {
    if (!this.model || !focalNode) return;
    const P = this.P;
    this.focalNode = focalNode;
    this.boundaryAlert = !!boundaryAlert;
    this.riskLevel = riskLevel || 'low';

    const validChords = (chords || []).filter(c => c && c.otherId).slice(0, 48);
    const validHop2 = (hop2Chords || []).filter(c => c && c.otherId && c.otherId !== focalNode.id).slice(0, 36);
    const protectedIds = new Set([focalNode.id]);
    for (const c of validChords) protectedIds.add(c.otherId);
    for (const c of validHop2) {
      protectedIds.add(c.otherId);
      if (c.viaId) protectedIds.add(c.viaId);
    }

    // 回收不再被当前焦点保护的上下文星槽（1+48+36+via 总数 <= 121 < CONTEXT_SLOTS=160）
    for (let k = 0; k < CONTEXT_SLOTS; k++) {
      const idx = this.contextSlotStart + k;
      if (idx >= this.N) break;
      const occ = P.nodeId[idx];
      const inSpotlight = this.spotlight && this.spotlight.protectedIds.has(occ);
      if (occ && !protectedIds.has(occ) && !inSpotlight) {
        this.starIndexByNodeId.delete(occ);
        P.active[idx] = 0;
        P.nodeId[idx] = null;
      }
    }

    const srcIdx = this._ensureNodeStar(focalNode.id, focalNode, protectedIds);
    this.focalPartIdx = srcIdx >= 0 ? srcIdx : 0;

    const now = performance.now();
    this.rays = [];
    for (const ch of validChords) {
      const dstIdx = this._ensureNodeStar(ch.otherId, null, protectedIds);
      if (dstIdx < 0 || dstIdx === this.focalPartIdx) continue;
      const rnd = mulberry32(hashStr(focalNode.id + '|' + ch.otherId + ':' + ch.direction));
      this.rays.push({
        srcIdx: this.focalPartIdx,
        dstIdx,
        otherId: ch.otherId,
        itemKey: ch.itemKey,
        dir: ch.direction,
        cat: ch.cat,
        catKey: catKey(ch.cat),
        sub: ch.isFfi ? 'ffi' : (ch.isTest ? 'test' : ''),
        checked: !!ch.checked,
        alert: !!ch.alert,
        crossModule: !!ch.crossModule,
        changed: !!ch.changed,
        archLift: (rnd() - 0.35) * 26,
        swirl: (rnd() - 0.5) * 34,
        featured: false,
        shortLabel: '',
        tipName: ch.tipName,
        tipKind: ch.tipKind,
        tipColor: ch.tipColor,
        reasonZh: ch.reasonZh || '',
        confidence: ch.confidence,
        fileLine: ch.fileLine || '',
        width: 1.3 + rnd() * 0.2,
        speed: 0.26 + rnd() * 0.34,
        phase: rnd(),
        delay: rnd() * 0.16
      });
    }

    this._recomputeActiveCount();
    this._buildHop2Rays(validHop2, protectedIds);
    this._recomputeActiveCount();
    this._pickFeaturedLabels();

    // 视角平滑转向焦点（飞入缩放中由 flyIn 相机接管，不打断 1.88 焦距）
    if (animateCamera && this.view.flyInSector < 0) {
      const srcU = P.u[this.focalPartIdx];
      // 焦点落在右前上方黄金弧线（u - yaw ≈ 0.62）：1-hop 主光束跨越星环中心黑洞舒展扇开，构图最有张力
      this.view.targetYaw = this.view.yaw + wrapAngle((srcU - 0.62) - this.view.yaw);
      this.view.targetPitch = 0.68;
      this.view.targetZoom = 1.0;
      this.targetPanX = 0; this.targetPanY = 0;
      this.view.spinHoldUntil = now + 4200;
    }
    this.view.selectedSector = focalNode.sectorIndex != null ? focalNode.sectorIndex : this.view.selectedSector;
    this.view.pulseRay = -1;
    this.view.burstStart = now;
    // 发射 650ms 三维雷达扫描环
    this.view.radarStart = now;
    this.radarEmitCount++;
  }

  /** 构建 2-hop 级联细丝（srcIdx 为 1-hop 桥接星、dstIdx 为 2-hop 目标真实星） */
  _buildHop2Rays(validHop2, protectedIds) {
    const rayByOtherId = new Map();
    const oneHopStarSet = new Set();
    for (const r of this.rays) { rayByOtherId.set(r.otherId, r.dstIdx); oneHopStarSet.add(r.dstIdx); }

    this.hop2Rays = [];
    for (const ch of validHop2) {
      let srcIdx = ch.viaId ? rayByOtherId.get(ch.viaId) : undefined;
      if (srcIdx == null && ch.viaId) srcIdx = this._ensureNodeStar(ch.viaId, null, protectedIds);
      if (srcIdx == null || srcIdx < 0) srcIdx = this.focalPartIdx;
      const dstIdx = this._ensureNodeStar(ch.otherId, null, protectedIds);
      if (dstIdx < 0 || dstIdx === srcIdx) continue;
      const rnd = mulberry32(hashStr('h2:' + (this.focalNode ? this.focalNode.id : '') + '|' + (ch.viaId || '') + '>' + ch.otherId));
      this.hop2Rays.push({
        srcIdx,
        bridgeIsOneHop: srcIdx !== this.focalPartIdx && oneHopStarSet.has(srcIdx),
        dstIdx,
        otherId: ch.otherId,
        viaId: ch.viaId || null,
        cat: ch.cat != null ? ch.cat : 2,
        catKey: ch.catKey || catKey(ch.cat != null ? ch.cat : 2),
        tipName: ch.tipName || ch.otherId,
        tipKind: ch.tipKind || '2 跳间接波及',
        fileLine: ch.fileLine || '',
        reasonZh: ch.reasonZh || '',
        confidence: ch.confidence,
        archLift: 10 + rnd() * 18,
        swirl: (rnd() - 0.5) * 34,
        speed: 0.16 + rnd() * 0.20,
        phase: rnd(),
        delay: 0.26 + rnd() * 0.40
      });
    }
  }

  /** 异步服务端 /neighbors 补充合并后，仅刷新 2-hop 细丝（不打断 1-hop 与雷达动画） */
  setHop2Chords(hop2Chords) {
    if (!this.model || !this.focalNode) return;
    const validHop2 = (hop2Chords || []).filter(c => c && c.otherId).slice(0, 36);
    const protectedIds = new Set([this.focalNode.id]);
    for (const r of this.rays) protectedIds.add(r.otherId);
    for (const c of validHop2) {
      protectedIds.add(c.otherId);
      if (c.viaId) protectedIds.add(c.viaId);
    }
    this._buildHop2Rays(validHop2, protectedIds);
    this._recomputeActiveCount();
  }

  /**
   * 独立聚光入口：只高亮传入的真实节点星与真实边光束，绝不改写普通单焦点 this.rays 语义。
   * - nodeIds：需要点亮的真实节点 id（疑似孤岛传模块节点 id 列表 + edges=[] 即只亮星不画虚构边）；
   * - edges：{ source, target } 真实边，每条光轨严格从 source 实体星画到 target 实体星（星对星）；
   * - tone：amber（互调/边界）/ cyan（边界）/ blue（枢纽汇入）。
   */
  setSpotlight(opts = {}) {
    if (!this.model) return { nodeCount: 0, beamCount: 0 };
    const P = this.P;
    const isPathKind = (opts.kind || 'custom') === 'path';
    const rawNodeIds = Array.isArray(opts.nodeIds) ? opts.nodeIds : [];
    const rawEdges = Array.isArray(opts.edges) ? opts.edges.slice(0, (opts.kind === 'impact' ? 200 : 120)) : [];
    const protectedIds = new Set();
    for (const id of rawNodeIds) { if (id != null && id !== '') protectedIds.add(String(id)); }

    const cleanEdges = [];
    const seenE = new Set();
    for (const e of rawEdges) {
      if (!e || e.source == null || e.target == null) continue;
      const s = String(e.source), t = String(e.target);
      if (!s || !t || s === t) continue;
      const key = `${s}->${t}`;
      if (seenE.has(key)) continue;
      seenE.add(key);
      protectedIds.add(s);
      protectedIds.add(t);
      cleanEdges.push({ source: s, target: t, color: typeof e.color === 'string' ? e.color : null });
    }

    // 分配星槽时的保护集：同时保护当前焦点、rays、hop2 已占用星点，绝不误伤普通 1-hop 星对星结构
    const allocProtected = new Set(protectedIds);
    if (this.focalNode && this.focalNode.id) allocProtected.add(this.focalNode.id);
    for (const r of this.rays) {
      allocProtected.add(r.otherId);
      if (P.nodeId[r.srcIdx]) allocProtected.add(P.nodeId[r.srcIdx]);
      if (P.nodeId[r.dstIdx]) allocProtected.add(P.nodeId[r.dstIdx]);
    }
    for (const r of this.hop2Rays) {
      allocProtected.add(r.otherId);
      if (r.viaId) allocProtected.add(r.viaId);
      if (P.nodeId[r.srcIdx]) allocProtected.add(P.nodeId[r.srcIdx]);
      if (P.nodeId[r.dstIdx]) allocProtected.add(P.nodeId[r.dstIdx]);
    }

    const idList = Array.from(protectedIds).slice(0, 130);
    const starIndices = new Set();
    const idxById = new Map();
    for (const id of idList) {
      const idx = this._ensureNodeStar(id, null, allocProtected);
      if (idx >= 0 && P.active[idx] && P.nodeId[idx] === id && !P.ambient[idx]) {
        starIndices.add(idx);
        idxById.set(id, idx);
      }
    }

    const starStyles = new Map();
    const lookupNodeColor = (id) => {
      const nc = opts.nodeColors;
      if (!nc) return null;
      return typeof nc.get === 'function' ? (nc.get(id) || null) : (nc[id] || null);
    };
    for (const [id, idx] of idxById.entries()) {
      const st = hexToSpotStyle(lookupNodeColor(id));
      if (st) starStyles.set(idx, st);
    }

    const beams = [];
    for (const e of cleanEdges) {
      const srcIdx = this.starIndexByNodeId.get(e.source);
      const dstIdx = this.starIndexByNodeId.get(e.target);
      if (srcIdx == null || dstIdx == null || srcIdx === dstIdx) continue;
      if (!P.active[srcIdx] || !P.active[dstIdx] || P.ambient[srcIdx] || P.ambient[dstIdx]) continue;
      if (P.nodeId[srcIdx] !== e.source || P.nodeId[dstIdx] !== e.target) continue;
      const rnd = mulberry32(hashStr(`sp:${e.source}>${e.target}`));
      beams.push({
        srcIdx, dstIdx, sourceId: e.source, targetId: e.target,
        archLift: isPathKind ? (rnd() - 0.5) * 6 : (rnd() - 0.5) * 30,
        swirl: isPathKind ? (rnd() - 0.5) * 10 : (rnd() - 0.5) * 42,
        speed: 0.28 + rnd() * 0.28,
        phase: rnd(),
        style: hexToSpotStyle(e.color)
      });
    }

    this.spotlight = {
      kind: opts.kind || 'custom',
      label: opts.label || '',
      tone: opts.tone || 'amber',
      protectedIds: new Set(idList),
      starIndices,
      beams,
      starStyles,
      hasCustomColors: starStyles.size > 0 || beams.some(b => b.style)
    };

    // 镜头轻转向聚光星群中心扇区（不打断飞入镜头，也不改变焦点节点）
    if (starIndices.size > 0 && this.view.flyInSector < 0) {
      let sumCos = 0, sumSin = 0;
      for (const idx of starIndices) {
        const ang = P.u[idx] * TAU;
        sumCos += Math.cos(ang);
        sumSin += Math.sin(ang);
      }
      const meanU = (Math.atan2(sumSin, sumCos) / TAU + 1) % 1;
      const now = performance.now();
      this.view.targetYaw = this.view.yaw + wrapAngle((meanU - 0.62) - this.view.yaw);
      this.view.targetPitch = 0.68;
      this.view.targetZoom = 1.0;
      this.targetPanX = 0; this.targetPanY = 0;
      this.view.spinHoldUntil = now + 5200;
      const firstIdx = starIndices.values().next().value;
      if (firstIdx != null && this.sectors[P.sector[firstIdx]]) {
        this.view.selectedSector = P.sector[firstIdx];
      }
    }
    this._recomputeActiveCount();
    return { nodeCount: starIndices.size, beamCount: beams.length };
  }

  /** 清除聚光并回收聚光专用的空闲上下文星槽（保留焦点 / rays / hop2 仍在使用的星点） */
  clearSpotlight() {
    if (!this.spotlight) return;
    this.spotlight = null;
    const keepIds = new Set();
    if (this.focalNode && this.focalNode.id) keepIds.add(this.focalNode.id);
    for (const r of this.rays) keepIds.add(r.otherId);
    for (const r of this.hop2Rays) {
      keepIds.add(r.otherId);
      if (r.viaId) keepIds.add(r.viaId);
    }
    const P = this.P;
    for (let k = 0; k < CONTEXT_SLOTS; k++) {
      const idx = this.contextSlotStart + k;
      if (idx >= this.N) break;
      const occ = P.nodeId[idx];
      if (occ && !keepIds.has(occ)) {
        this.starIndexByNodeId.delete(occ);
        P.active[idx] = 0;
        P.nodeId[idx] = null;
      }
    }
    this._recomputeActiveCount();
  }

  _pickFeaturedLabels() {
    const P = this.P;
    const srcU = P.u[this.focalPartIdx] || 0;
    const focalLabel = this.focalNode ? this.focalNode.name : '';
    const pickedAngles = [srcU];
    const pickedNames = new Set([focalLabel]);
    const focalSec = this.focalNode ? this.focalNode.sectorIndex : -1;

    // 命中星微标签瘦身：去掉与焦点重复的冗长前缀并中段省略，避免超长标识符挡住星团（完整符号名保留在悬停浮签与抽屉）
    const shortTag = (raw, isAlert) => {
      let s = String(raw || '').replace(/^@C\s+/, '').replace(/^symbol:/, '');
      const maxLen = 24;
      if (s.length > maxLen && focalLabel) {
        let p = 0;
        const lim = Math.min(s.length, focalLabel.length);
        while (p < lim && s[p] === focalLabel[p]) p++;
        if (p >= 8) {
          // 退回到驼峰或下划线词边界，避免截断单词中间
          let cut = p;
          while (cut > 6 && cut < s.length && !/[A-Z_:.]/.test(s[cut])) cut--;
          if (cut >= 6 && s.length - cut >= 6) s = `…${s.slice(cut)}`;
        }
      }
      if (s.length > maxLen) {
        s = `${s.slice(0, 12)}…${s.slice(-(maxLen - 13))}`;
      }
      return isAlert && s.indexOf('!') < 0 ? `${s} !` : s;
    };

    const tryFeature = (predicate, maxPick, minGap = 0.42) => {
      let got = 0;
      for (const r of this.rays) {
        if (got >= maxPick) break;
        if (r.featured || !predicate(r)) continue;
        const lbl = shortTag(r.tipName, r.alert && r.sub === 'ffi');
        if (pickedNames.has(lbl)) continue;
        const uDst = P.u[r.dstIdx];
        if (pickedAngles.some(au => Math.abs(wrapAngle(uDst - au)) < minGap)) continue;
        r.featured = true;
        r.shortLabel = lbl;
        pickedAngles.push(uDst);
        pickedNames.add(lbl);
        got++;
      }
    };

    tryFeature(r => r.changed && r.cat !== 1, 1);
    tryFeature(r => r.cat === 1 && !r.checked, 1);
    tryFeature(r => r.cat === 1 && !r.checked, 1);
    tryFeature(r => r.cat === 2 && (r.alert || r.sub === 'ffi'), 1);
    tryFeature(r => r.cat === 0 && P.sector[r.dstIdx] !== focalSec, 2);
    tryFeature(r => r.cat === 2 && r.sub === 'test', 1);
    tryFeature(r => r.cat === 0, 5);
    if (pickedAngles.length < 3) {
      tryFeature(() => true, 3 - (pickedAngles.length - 1), 0.08);
    }
  }

  setReviewedForItem(itemKey, checked) {
    for (const r of this.rays) {
      if (r.itemKey === itemKey && r.cat === 1) r.checked = !!checked;
    }
  }

  /** 点击右侧面板某行时，在星环上打出对应真实光束的强调脉冲 */
  pulseForItem(itemKey, otherId) {
    let found = -1;
    for (let i = 0; i < this.rays.length; i++) {
      if (this.rays[i].itemKey === itemKey) { found = i; break; }
    }
    if (found < 0 && otherId) {
      for (let i = 0; i < this.rays.length; i++) {
        if (this.rays[i].otherId === otherId) { found = i; break; }
      }
    }
    if (found >= 0) {
      this.view.pulseRay = found;
      this.view.pulseStart = performance.now();
    }
    return found >= 0;
  }

  focusSector(s) {
    const sec = this.sectors[s];
    if (!sec) return;
    this.view.selectedSector = s;
    const uMid = (sec.uStart + sec.uEnd) * 0.5;
    this.view.targetYaw = this.view.yaw + wrapAngle((uMid - 1.45) - this.view.yaw);
    this.targetPanX = 0; this.targetPanY = 0;
    this.view.targetZoom = 1.0;
    this.view.spinHoldUntil = performance.now() + 4500;
    this.onSelectSector(s);
  }

  /** 电影级飞入缩放：聚焦模块扇区（zoom=1.88，扇区转向正前，非目标扇区 0.26 alpha） */
  flyInToSector(s) {
    const sec = this.sectors[s];
    if (!sec) return;
    const now = performance.now();
    this.view.flyInSector = s;
    this.view.selectedSector = s;
    this.flyInLabel = sec.fullLabel || sec.label;
    this.flyInNodeId = null;

    const uMid = (sec.uStart + sec.uEnd) * 0.5;
    const tYaw = this.view.yaw + wrapAngle((uMid - Math.PI / 2) - this.view.yaw);
    const tPitch = 0.70;
    this.view.targetYaw = tYaw;
    this.view.targetPitch = tPitch;
    this.view.targetZoom = 1.88;
    this.view.spinHoldUntil = now + 1e9; // 飞入期间锁定自动旋转，让镜头稳稳悬停在该邻域

    // 精确相机平移补偿：旋转+缩放到目标姿态后，补偿量使扇区中心精确落在视野甜点位
    const scale = this._projScaleFor(1.88);
    const cx = this.drawerOpen ? 0.395 : 0.50;
    const goalX = this.stageW * cx, goalY = this.stageH * 0.49;
    const pt = this._projectWith(
      (R_MAJOR + 6) * Math.cos(uMid), 18, (R_MAJOR + 6) * Math.sin(uMid),
      tYaw, tPitch, this.view.roll, goalX, goalY, scale
    );
    this.targetPanX = clamp(goalX - pt[0], -380, 380);
    this.targetPanY = clamp(goalY - pt[1], -260, 260);

    this.view.radarStart = now;
    this.radarEmitCount++;
    this.onFlyIn({ active: true, sectorIndex: s, nodeId: null, label: this.flyInLabel });
  }

  /** 电影级飞入缩放：聚焦单颗真实星 */
  flyInToStar(starIndex, nodeId) {
    const P = this.P;
    if (starIndex < 0 || starIndex >= this.N || !P.active[starIndex]) return;
    const now = performance.now();
    const s = P.sector[starIndex];
    this.view.flyInSector = s;
    this.flyInNodeId = nodeId || P.nodeId[starIndex] || null;
    const node = this.flyInNodeId ? this.model.nodesById.get(this.flyInNodeId) : null;
    this.flyInLabel = node ? (node.name || node.label) : (this.sectors[s] ? (this.sectors[s].fullLabel || this.sectors[s].label) : '局部邻域');

    const u = P.u[starIndex];
    const tYaw = this.view.yaw + wrapAngle((u - Math.PI / 2) - this.view.yaw);
    const tPitch = 0.70;
    this.view.targetYaw = tYaw;
    this.view.targetPitch = tPitch;
    this.view.targetZoom = 1.88;
    this.view.spinHoldUntil = now + 1e9;

    const scale = this._projScaleFor(1.88);
    const cx = this.drawerOpen ? 0.395 : 0.50;
    const goalX = this.stageW * cx, goalY = this.stageH * 0.49;
    const pt = this._projectWith(P.x[starIndex], P.y[starIndex], P.z[starIndex], tYaw, tPitch, this.view.roll, goalX, goalY, scale);
    this.targetPanX = clamp(goalX - pt[0], -380, 380);
    this.targetPanY = clamp(goalY - pt[1], -260, 260);

    this.view.radarStart = now;
    this.radarEmitCount++;
    this.onFlyIn({ active: true, sectorIndex: s, nodeId: this.flyInNodeId, label: this.flyInLabel });
  }

  isFlyIn() { return this.view.flyInSector >= 0; }

  /** 拉回全景：zoom=1.0、平移归零、非目标扇区亮度平滑恢复 */
  exitFlyIn(notify = true) {
    if (this.view.flyInSector < 0) return false;
    this.view.flyInSector = -1;
    this.flyInNodeId = null;
    this.view.targetZoom = 1.0;
    this.view.targetPitch = 0.68;
    this.targetPanX = 0;
    this.targetPanY = 0;
    this.view.spinHoldUntil = performance.now() + 2600;
    if (notify) this.onFlyIn({ active: false });
    return true;
  }

  resetView() {
    if (this.view.flyInSector >= 0) this.exitFlyIn(true);
    const P = this.P;
    if (this.focalPartIdx >= 0 && P.active[this.focalPartIdx]) {
      const u = P.u[this.focalPartIdx];
      this.view.targetYaw = this.view.yaw + wrapAngle((u - 1.45) - this.view.yaw);
    } else {
      this.view.targetYaw = -0.22;
    }
    this.view.targetPitch = 0.68;
    this.view.targetZoom = 1.0;
    this.targetPanX = 0;
    this.targetPanY = 0;
    this.view.spinHoldUntil = performance.now() + 3600;
  }

  /* ================= 三维投影与几何工具 ================= */

  _updateViewBasis(yaw = this.view.yaw, pitch = this.view.pitch, roll = this.view.roll) {
    this.cosY = Math.cos(yaw); this.sinY = Math.sin(yaw);
    this.cosP = Math.cos(pitch); this.sinP = Math.sin(pitch);
    this.cosR = Math.cos(roll); this.sinR = Math.sin(roll);
  }

  _rot(x, y, z, out) {
    const x1 = x * this.cosY + z * this.sinY;
    const z1 = -x * this.sinY + z * this.cosY;
    const y2 = y * this.cosP - z1 * this.sinP;
    const z2 = y * this.sinP + z1 * this.cosP;
    out[0] = x1 * this.cosR - y2 * this.sinR;
    out[1] = x1 * this.sinR + y2 * this.cosR;
    out[2] = z2;
  }

  _project(x, y, z, out) {
    this._rot(x, y, z, this._tmp3);
    const z2 = this._tmp3[2];
    const persp = FOV / Math.max(120, FOV - z2);
    const s = this.projScale * persp;
    out[0] = this.projCX + this._tmp3[0] * s;
    out[1] = this.projCY - this._tmp3[1] * s;
    out[2] = z2;
    out[3] = persp;
  }

  /** 不污染当前帧相机状态的纯函数投影（用于计算飞入相机的目标平移补偿） */
  _projectWith(x, y, z, yaw, pitch, roll, cx, cy, scale) {
    const cosY = Math.cos(yaw), sinY = Math.sin(yaw);
    const cosP = Math.cos(pitch), sinP = Math.sin(pitch);
    const cosR = Math.cos(roll), sinR = Math.sin(roll);
    const x1 = x * cosY + z * sinY;
    const z1 = -x * sinY + z * cosY;
    const y2 = y * cosP - z1 * sinP;
    const z2 = y * sinP + z1 * cosP;
    const xr = x1 * cosR - y2 * sinR;
    const yr = x1 * sinR + y2 * cosR;
    const persp = FOV / Math.max(120, FOV - z2);
    const s = scale * persp;
    return [cx + xr * s, cy - yr * s];
  }

  _syncCanvasSize() {
    const dpr = Math.min(window.devicePixelRatio || 1, 2);
    const rect = this.canvas.getBoundingClientRect();
    this.stageW = Math.max(1, rect.width);
    this.stageH = Math.max(1, rect.height);
    const w = Math.round(this.stageW * dpr), h = Math.round(this.stageH * dpr);
    if (this.canvas.width !== w || this.canvas.height !== h) { this.canvas.width = w; this.canvas.height = h; }
    this.ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
  }

  _tick(now, dt) {
    const v = this.view;
    const t0 = performance.now();
    v.time += dt;
    const k = 1 - Math.exp(-dt * 5.5);
    v.yaw = lerp(v.yaw, v.targetYaw, k);
    v.pitch = lerp(v.pitch, v.targetPitch, k);
    v.zoom = lerp(v.zoom, v.targetZoom, k);
    this._panX = lerp(this._panX, this.targetPanX, k);
    this._panY = lerp(this._panY, this.targetPanY, k);

    // 抽屉开合驱动的空间相机中心横移：关 = W*0.50（正中），开 = W*0.395（开放左区居中）
    const targetCxRatio = this.drawerOpen ? 0.395 : 0.50;
    this._cxRatio = lerp(this._cxRatio, targetCxRatio, 1 - Math.exp(-dt * 7.5));
    if (Math.abs(this._cxRatio - targetCxRatio) < 0.00015) this._cxRatio = targetCxRatio;
    if (Math.abs(this._panX - this.targetPanX) < 0.02) this._panX = this.targetPanX;
    if (Math.abs(this._panY - this.targetPanY) < 0.02) this._panY = this.targetPanY;

    // 扇区亮度平滑过渡（非目标扇区目标 0.26，其余回到 1.0）
    const S = this.sectors.length;
    const dk = 1 - Math.exp(-dt * 7.0);
    for (let s = 0; s < S; s++) {
      const targetDim = v.flyInSector >= 0 && s !== v.flyInSector ? 0.26 : 1;
      const cur = this._secDim[s] != null ? this._secDim[s] : 1;
      this._secDim[s] = Math.abs(cur - targetDim) < 0.002 ? targetDim : lerp(cur, targetDim, dk);
    }

    if (v.autoSpin && now > v.spinHoldUntil && this.visible && v.flyInSector < 0) {
      const d = dt * 0.055;
      v.yaw += d; v.targetYaw += d;
    }
    if (this.visible && this.model) {
      this._syncCanvasSize();
      this._render(now);
      this._lastFrameMs = performance.now() - t0;
      this._frameCount++;
    }
  }

  _catStyle(r) {
    if (r.cat === 0) return { core: '#ffffff', glow: 'rgba(190,232,255,0.26)', dot: '#ffffff' };
    if (r.cat === 1) {
      if (r.checked) return { core: '#34d399', glow: 'rgba(52,211,153,0.24)', dot: '#6ee7b7' };
      return { core: '#fbbf24', glow: 'rgba(251,191,36,0.22)', dot: '#ffd166' };
    }
    const red = r.alert || this.boundaryAlert;
    return red
      ? { core: '#ff4d6d', glow: 'rgba(255,77,109,0.26)', dot: '#ff8fa0' }
      : { core: '#2dd4bf', glow: 'rgba(45,212,191,0.24)', dot: '#7ef0df' };
  }

  _render(now) {
    const ctx = this.ctx;
    const W = this.stageW, H = this.stageH;
    const S = this.sectors.length;
    const P = this.P;
    const state = this.view;
    if (!S) {
      ctx.fillStyle = '#050608';
      ctx.fillRect(0, 0, W, H);
      return;
    }

    // 深空底景：柔和深空蓝黑径向渐变 + 微星尘（无硬圆环参考线）
    this._updateViewBasis();
    this.projScale = this._projScaleFor(state.zoom, W, H);
    this.projCX = W * this._cxRatio + this._panX;
    this.projCY = H * 0.50 + this._panY;

    const bgGrad = ctx.createRadialGradient(this.projCX, this.projCY, 10, W * 0.5, H * 0.5, Math.max(W, H) * 0.72);
    bgGrad.addColorStop(0, '#0a101b');
    bgGrad.addColorStop(0.55, '#06090f');
    bgGrad.addColorStop(1, '#040507');
    ctx.fillStyle = bgGrad;
    ctx.fillRect(0, 0, W, H);
    for (let i = 0; i < this.dust.length; i++) {
      const d = this.dust[i];
      const tw = 0.72 + 0.28 * Math.sin(state.time * 0.6 + d.ph);
      ctx.fillStyle = `rgba(168,200,240,${(d.a * tw).toFixed(3)})`;
      ctx.fillRect(d.x * W, d.y * H, d.r, d.r);
    }

    const secAct = this.sectors[state.selectedSector] || this.sectors[0];
    const bgGlow = ctx.createRadialGradient(this.projCX, this.projCY, 20, this.projCX, this.projCY, Math.min(W, H) * 0.58);
    bgGlow.addColorStop(0, 'rgba(16,24,38,0.42)');
    bgGlow.addColorStop(0.55, `rgba(${secAct.rgb0[0]},${secAct.rgb0[1]},${secAct.rgb0[2]},0.055)`);
    bgGlow.addColorStop(1, 'rgba(5,6,8,0)');
    ctx.fillStyle = bgGlow;
    ctx.fillRect(0, 0, W, H);

    // 0.5) 有机发光星云体积晕（双层宽柔光弧 + 扇区星云团，完全替代原先两条硬几何轨道线）
    ctx.save();
    ctx.globalCompositeOperation = 'lighter';
    ctx.lineCap = 'round';
    ctx.lineJoin = 'round';
    const glowPt = [0, 0, 0, 0];
    for (let s = 0; s < S; s++) {
      const sec = this.sectors[s];
      const dim = this._secDim[s] != null ? this._secDim[s] : 1;
      const isSel = s === state.selectedSector;
      const breathe = 0.9 + 0.1 * Math.sin(state.time * 0.7 + s * 1.3);
      const rgb = `${sec.rgb0[0]},${sec.rgb0[1]},${sec.rgb0[2]}`;
      // B4 反向依赖亮度梯度：被越多模块/项目依赖的扇区星云越通透明亮，0 依赖叶子柔和退后（克制不过曝）
      const depW = sec.depWeight || 0;
      const depGlow = 0.55 + depW * 0.75;

      // 外层宽晕
      ctx.strokeStyle = `rgba(${rgb},${Math.min(0.068, (isSel ? 0.044 : 0.028) * breathe * dim * depGlow).toFixed(4)})`;
      ctx.lineWidth = (isSel ? 72 : 58) * (0.92 + depW * 0.20);
      ctx.beginPath();
      for (let k = 0; k <= 28; k++) {
        const u = lerp(sec.uStart - 0.01, sec.uEnd + 0.01, k / 28);
        const rr = R_MAJOR + R_MINOR * 0.38;
        const yy = 8 + 5 * Math.sin(u * 5 + s) + depW * 5;
        this._project(rr * Math.cos(u), yy, rr * Math.sin(u), glowPt);
        if (k === 0) ctx.moveTo(glowPt[0], glowPt[1]); else ctx.lineTo(glowPt[0], glowPt[1]);
      }
      ctx.stroke();

      // 内层亮雾带
      ctx.strokeStyle = `rgba(${rgb},${Math.min(0.078, (isSel ? 0.048 : 0.032) * breathe * dim * depGlow).toFixed(4)})`;
      ctx.lineWidth = (isSel ? 28 : 22) * (0.90 + depW * 0.24);
      ctx.beginPath();
      for (let k = 0; k <= 28; k++) {
        const u = lerp(sec.uStart + 0.015, sec.uEnd - 0.015, k / 28);
        const rr = R_MAJOR + R_MINOR * 0.32;
        this._project(rr * Math.cos(u), 11 + depW * 4, rr * Math.sin(u), glowPt);
        if (k === 0) ctx.moveTo(glowPt[0], glowPt[1]); else ctx.lineTo(glowPt[0], glowPt[1]);
      }
      ctx.stroke();

      // 扇区有机星云团（柔和径向云团，非同心圆）
      for (let p = 0; p < 2; p++) {
        const u = lerp(sec.uStart + 0.04, sec.uEnd - 0.04, p === 0 ? 0.28 : 0.72);
        const rr = R_MAJOR + (p === 0 ? -8 : 12);
        this._project(rr * Math.cos(u), 16 + depW * 6, rr * Math.sin(u), glowPt);
        const rad = (isSel ? 90 : 70) * (0.90 + depW * 0.22) * state.zoom * dim;
        if (rad < 8) continue;
        const ng = ctx.createRadialGradient(glowPt[0], glowPt[1], 0, glowPt[0], glowPt[1], rad);
        ng.addColorStop(0, `rgba(${rgb},${Math.min(0.068, 0.032 * (0.60 + depW * 0.85) * dim).toFixed(4)})`);
        ng.addColorStop(0.55, `rgba(${rgb},${Math.min(0.032, 0.013 * (0.60 + depW * 0.80) * dim).toFixed(4)})`);
        ng.addColorStop(1, `rgba(${rgb},0)`);
        ctx.fillStyle = ng;
        ctx.beginPath(); ctx.arc(glowPt[0], glowPt[1], rad, 0, TAU); ctx.fill();
      }
    }
    ctx.restore();

    // 1) 外晕放射流线（前后两批深度遮挡，柔光 corona；按反向依赖 depWeight 拉开克制亮度梯度）
    ctx.save();
    ctx.globalCompositeOperation = 'lighter';
    const coronaPtsA = [0, 0, 0, 0], coronaPtsB = [0, 0, 0, 0], coronaRot = [0, 0, 0];
    for (let s = 0; s < S; s++) {
      const sec = this.sectors[s];
      const dim = this._secDim[s] != null ? this._secDim[s] : 1;
      const dw = sec.depWeight || 0;
      const depFactor = 0.56 + dw * 0.68;
      ctx.lineWidth = 0.82 + dw * 0.32;
      const c = mixRgb(sec.rgb0, sec.rgb1, 0.45);
      for (const pass of [0, 1]) {
        ctx.strokeStyle = `rgba(${c[0]},${c[1]},${c[2]},${Math.min(0.28, (pass === 0 ? 0.070 : 0.19) * dim * depFactor).toFixed(4)})`;
        ctx.beginPath();
        for (let i = 0; i < this.corona.length; i++) {
          const k = this.corona[i];
          if (k.s !== s) continue;
          this._rot(k.x0, k.y0, k.z0, coronaRot);
          const front = coronaRot[2] > -20;
          if ((pass === 1) !== front) continue;
          this._project(k.x0, k.y0, k.z0, coronaPtsA);
          this._project(k.x0 + k.dx, k.y0 + k.dy, k.z0 + k.dz, coronaPtsB);
          ctx.moveTo(coronaPtsA[0], coronaPtsA[1]);
          ctx.lineTo(coronaPtsB[0], coronaPtsB[1]);
        }
        ctx.stroke();
      }
    }
    ctx.restore();

    // 2) 粒子三维投影与深度排序
    const nAct = this.activeCount;
    let writeOrder = 0;
    for (let i = 0; i < nAct; i++) {
      if (!P.active[i]) continue;
      this._rot(P.x[i], P.y[i], P.z[i], this._tmp3);
      const z2 = this._tmp3[2];
      const persp = FOV / Math.max(120, FOV - z2);
      const s = this.projScale * persp;
      P.sx[i] = this.projCX + this._tmp3[0] * s;
      P.sy[i] = this.projCY - this._tmp3[1] * s;
      P.depth[i] = z2;
      this.orderIdx[writeOrder++] = i;
    }
    const depthArr = P.depth;
    const activeOrder = this.orderIdx.subarray(0, writeOrder);
    activeOrder.sort((a, b) => depthArr[a] - depthArr[b]);

    // 3) 高连接度枢纽星三维浮雕星核光晕（只给真正枢纽星加柔光晕，避免千星叠加过曝）
    ctx.globalCompositeOperation = 'lighter';
    for (let n = 0; n < writeOrder; n++) {
      const i = activeOrder[n];
      if (P.ambient[i]) continue;
      const rel = P.relief[i];
      const dw = P.depW[i];
      const isHub = P.hub[i] || rel >= 11;
      if (!isHub) continue;
      const s = P.sector[i];
      const dim = this._secDim[s] != null ? this._secDim[s] : 1;
      const spotDim = this.spotlight ? (this.spotlight.starIndices.has(i) ? 1.0 : 0.14) : 1.0;
      const df = clamp((P.depth[i] + 220) / 440, 0.08, 1);
      const inFocus = s === state.selectedSector ? 1.25 : 1;
      const r = P.size[i] * this.projScale * 0.88 * (0.8 + df * 0.4);
      const haloBoost = clamp(rel / 28 + dw * 0.22, 0, 1.0);
      const a1 = clamp((0.065 + haloBoost * 0.085) * df * inFocus * dim * spotDim, 0, 0.26);
      ctx.fillStyle = `rgba(${P.cr[i]},${P.cg[i]},${P.cb[i]},${a1.toFixed(3)})`;
      ctx.beginPath(); ctx.arc(P.sx[i], P.sy[i], Math.max(2, r * (2.1 + haloBoost * 0.95)), 0, TAU); ctx.fill();
      const a2 = clamp((0.07 + haloBoost * 0.08) * df * dim * spotDim, 0, 0.24);
      ctx.fillStyle = `rgba(${P.cr[i]},${P.cg[i]},${P.cb[i]},${a2.toFixed(3)})`;
      ctx.beginPath(); ctx.arc(P.sx[i], P.sy[i], Math.max(1.4, r * 1.12), 0, TAU); ctx.fill();
    }

    // 3.5) 全仓环境星丛连线（按扇区颜色分批一次 stroke，220+ 真实跨模块弧线编织整张星环）
    const c1p = this._projA, c2p = this._projB;
    const ambScreen = this._ambScreen;
    for (let i = 0; i < this.ambientWeb.length; i++) {
      const w = this.ambientWeb[i];
      this._project(w.c1x, w.c1y, w.c1z, c1p);
      this._project(w.c2x, w.c2y, w.c2z, c2p);
      const o = i * 8;
      ambScreen[o] = P.sx[w.aIdx]; ambScreen[o + 1] = P.sy[w.aIdx];
      ambScreen[o + 2] = c1p[0]; ambScreen[o + 3] = c1p[1];
      ambScreen[o + 4] = c2p[0]; ambScreen[o + 5] = c2p[1];
      ambScreen[o + 6] = P.sx[w.bIdx]; ambScreen[o + 7] = P.sy[w.bIdx];
    }

    ctx.lineWidth = 0.85;
    ctx.lineCap = 'round';
    for (let s = 0; s < S; s++) {
      const bucket = this.ambientBuckets[s];
      if (!bucket || !bucket.length) continue;
      const sec = this.sectors[s];
      const dim = this._secDim[s] != null ? this._secDim[s] : 1;
      if (dim < 0.01) continue;
      const isSel = s === state.selectedSector;
      const alpha = (isSel ? 0.105 : 0.082) * dim; // ethereal 0.055–0.11 区间
      const c = mixRgb(mixRgb(sec.rgb0, sec.rgb1, 0.45), [215, 236, 255], 0.30);
      ctx.strokeStyle = `rgba(${c[0]},${c[1]},${c[2]},${alpha.toFixed(3)})`;
      ctx.beginPath();
      for (let j = 0; j < bucket.length; j++) {
        const o = bucket[j] * 8;
        ctx.moveTo(ambScreen[o], ambScreen[o + 1]);
        ctx.bezierCurveTo(ambScreen[o + 2], ambScreen[o + 3], ambScreen[o + 4], ambScreen[o + 5], ambScreen[o + 6], ambScreen[o + 7]);
      }
      ctx.stroke();
    }

    // 40–55 颗慢速漂移微光子（沿环境星丛弧缓缓流动，像活着的神经突触）
    for (let i = 0; i < this.ambientPhotons.length; i++) {
      const ph = this.ambientPhotons[i];
      const w = this.ambientWeb[ph.webIdx];
      if (!w) continue;
      const dim = this._secDim[w.sector] != null ? this._secDim[w.sector] : 1;
      if (dim < 0.08) continue;
      const t = (state.time * ph.speed + ph.phase) % 1;
      const mt = 1 - t;
      const o = ph.webIdx * 8;
      const px = mt * mt * mt * ambScreen[o] + 3 * mt * mt * t * ambScreen[o + 2] + 3 * mt * t * t * ambScreen[o + 4] + t * t * t * ambScreen[o + 6];
      const py = mt * mt * mt * ambScreen[o + 1] + 3 * mt * mt * t * ambScreen[o + 3] + 3 * mt * t * t * ambScreen[o + 5] + t * t * t * ambScreen[o + 7];
      const sec = this.sectors[w.sector] || secAct;
      ctx.fillStyle = `rgba(${sec.rgb1[0]},${sec.rgb1[1]},${sec.rgb1[2]},${(0.16 * dim).toFixed(3)})`;
      ctx.beginPath(); ctx.arc(px, py, 3.8, 0, TAU); ctx.fill();
      ctx.fillStyle = `rgba(${Math.min(255, sec.rgb1[0] + 55)},${Math.min(255, sec.rgb1[1] + 55)},${Math.min(255, sec.rgb1[2] + 55)},${(0.72 * dim).toFixed(3)})`;
      ctx.beginPath(); ctx.arc(px, py, 1.35, 0, TAU); ctx.fill();
    }

    // 3.6) 批量颜色桶绘制真实星体与环境星尘（覆盖在细丝之上，星体更清晰）
    ctx.globalCompositeOperation = 'source-over';
    const touched = [];
    const buckets = this.pBuckets;
    for (let n = 0; n < writeOrder; n++) {
      const i = activeOrder[n];
      const s = P.sector[i];
      const dim = this._secDim[s] != null ? this._secDim[s] : 1;
      const df = clamp((P.depth[i] + 225) / 450, 0.12, 1);
      let a;
      if (P.ambient[i]) {
        a = clamp(0.20 * (0.58 + 0.62 * df), 0.06, 0.24) * (0.45 + 0.55 * dim);
      } else {
        a = 0.24 + 0.76 * df;
        if (s === state.selectedSector) a = Math.min(1, a * 1.12);
        else a *= 0.82;
        if (P.deg[i] <= 1 && P.relief[i] < 5 && P.depW[i] < 0.2) a *= 0.80; // 低连接叶星略柔和
        // 按传递反向依赖拉开克制亮度层级：0 依赖叶子柔和退后（0.70×），高依赖底座清晰提亮（1.08×）
        const secDep = (this.sectors[s] && this.sectors[s].depWeight) || P.depW[i] || 0;
        a = Math.min(1, a * (0.70 + secDep * 0.38));
        if (i === state.hoverP) a = 1;
        a *= dim;
      }
      if (this.spotlight) a *= this.spotlight.starIndices.has(i) ? 1.0 : 0.15;
      a = clamp(a, 0, 1);
      P.alpha[i] = a;
      const lvl = Math.round(a * ALPHA_LEVELS);
      if (!buckets[s]) continue;
      const list = buckets[s][P.palK[i]][lvl];
      if (list.length === 0) touched.push(list);
      list.push(i);
    }
    for (let b = 0; b < touched.length; b++) {
      const list = touched[b];
      if (!list.length) continue;
      const i0 = list[0];
      ctx.fillStyle = this.colorLut[P.sector[i0]][P.palK[i0]][Math.round(P.alpha[i0] * ALPHA_LEVELS)];
      ctx.beginPath();
      let hasArc = false;
      for (let k = 0; k < list.length; k++) {
        const i = list[k];
        const px = P.sx[i], py = P.sy[i];
        const df = clamp((P.depth[i] + 225) / 450, 0.12, 1);
        const isAmb = P.ambient[i];
        const rad = isAmb
          ? Math.max(0.7, P.size[i] * (0.65 + 0.5 * df))
          : Math.max(0.85, P.size[i] * (0.70 + 0.62 * df) * Math.sqrt(state.zoom));
        if (rad < 1.3) ctx.rect(px - rad, py - rad, rad * 2, rad * 2);
        else { ctx.moveTo(px + rad, py); ctx.arc(px, py, rad, 0, TAU); hasArc = true; }
      }
      ctx.fill();
      list.length = 0;
    }

    if (state.hoverP >= 0 && P.active[state.hoverP] && !P.ambient[state.hoverP]) {
      const i = state.hoverP;
      ctx.strokeStyle = 'rgba(255,255,255,0.85)';
      ctx.lineWidth = 1.2;
      ctx.beginPath(); ctx.arc(P.sx[i], P.sy[i], 6.5, 0, TAU); ctx.stroke();
    }

    // 4) 焦点实体星三维屏幕坐标
    const srcI = clamp(this.focalPartIdx, 0, this.N - 1);
    const fx = P.sx[srcI], fy = P.sy[srcI];
    if (!P.active[srcI]) { return; }

    const tcEl = this.tacticalCard;
    const tcVisible = !!(tcEl && tcEl.style.display !== 'none' && !tcEl.classList.contains('is-hidden') && tcEl.getAttribute('aria-hidden') !== 'true');
    this._tcVisible = tcVisible;
    let calloutRect = { x: -9999, y: -9999, w: 0, h: 0 };
    if (tcVisible) {
      const stRect = this.stage.getBoundingClientRect();
      const tcB = tcEl.getBoundingClientRect();
      calloutRect = { x: tcB.left - stRect.left, y: tcB.top - stRect.top, w: tcB.width, h: tcB.height };
    }
    let ctrlRectSafe = { x: -9999, y: -9999, w: 0, h: 0 };
    if (this.torusControls && this.torusControls.style.display !== 'none') {
      const stRect = this.stage.getBoundingClientRect();
      const cbB = this.torusControls.getBoundingClientRect();
      ctrlRectSafe = { x: cbB.left - stRect.left, y: cbB.top - stRect.top, w: cbB.width, h: cbB.height };
    }

    // 5) 真实三维星 -> 真实三维星立体拱弧 1-hop 光束计算
    const prog = clamp((now - state.burstStart) / 580, 0, 1);
    const smoothProg = 0.36 + 0.64 * (1 - Math.pow(1 - prog, 2.2));
    const _c1p = [0, 0, 0, 0], _c2p = [0, 0, 0, 0];

    for (let i = 0; i < this.rays.length; i++) {
      const r = this.rays[i];
      const localP = clamp((smoothProg - r.delay * 0.5) / (1 - r.delay * 0.5), 0, 1);
      const dstI = r.dstIdx;
      const ex3 = P.x[dstI], ey3 = P.y[dstI], ez3 = P.z[dstI];
      const dx3 = ex3 - P.x[srcI], dy3 = ey3 - P.y[srcI], dz3 = ez3 - P.z[srcI];
      const dist3 = Math.hypot(dx3, dy3, dz3) || 1;
      const lenXZ = Math.hypot(dx3, dz3) || 1;
      const nx = -dz3 / lenXZ, nz = dx3 / lenXZ;
      const archH = 22 + dist3 * 0.27 + r.archLift;
      const pullIn = dist3 > 165 ? 0.88 : 1.0;

      const c1x3 = lerp(P.x[srcI], ex3, 0.28) * pullIn + nx * r.swirl;
      const c1y3 = lerp(P.y[srcI], ey3, 0.28) + archH * 0.90;
      const c1z3 = lerp(P.z[srcI], ez3, 0.28) * pullIn + nz * r.swirl;

      const c2x3 = lerp(P.x[srcI], ex3, 0.72) * pullIn + nx * r.swirl * 0.65;
      const c2y3 = lerp(P.y[srcI], ey3, 0.72) + archH * 0.92;
      const c2z3 = lerp(P.z[srcI], ez3, 0.72) * pullIn + nz * r.swirl * 0.65;

      this._project(c1x3, c1y3, c1z3, _c1p);
      this._project(c2x3, c2y3, c2z3, _c2p);
      const bx3 = P.sx[dstI], by3 = P.sy[dstI];

      if (localP >= 0.999) {
        this.curveCache[i] = [fx, fy, _c1p[0], _c1p[1], _c2p[0], _c2p[1], bx3, by3];
        this.curveEndCache[i] = [bx3, by3];
      } else {
        const u = localP;
        const q0x = lerp(fx, _c1p[0], u), q0y = lerp(fy, _c1p[1], u);
        const q1x = lerp(_c1p[0], _c2p[0], u), q1y = lerp(_c1p[1], _c2p[1], u);
        const q2x = lerp(_c2p[0], bx3, u), q2y = lerp(_c2p[1], by3, u);
        const r0x = lerp(q0x, q1x, u), r0y = lerp(q0y, q1y, u);
        const r1x = lerp(q1x, q2x, u), r1y = lerp(q1y, q2y, u);
        const sxEnd = lerp(r0x, r1x, u), syEnd = lerp(r0y, r1y, u);
        this.curveCache[i] = [fx, fy, q0x, q0y, r0x, r0y, sxEnd, syEnd];
        this.curveEndCache[i] = [sxEnd, syEnd];
      }
    }

    // 5.2) 2-hop 间接波及级联细丝（从 1-hop 命中星出发、0.85px、alpha 0.36，柔和终点星火）
    for (let i = 0; i < this.hop2Rays.length; i++) {
      const r = this.hop2Rays[i];
      const localP = clamp((smoothProg - r.delay * 0.6) / (1 - r.delay * 0.6), 0, 1);
      const s0x = P.sx[r.srcIdx], s0y = P.sy[r.srcIdx];
      const ex3 = P.x[r.dstIdx], ey3 = P.y[r.dstIdx], ez3 = P.z[r.dstIdx];
      const sx3 = P.x[r.srcIdx], sy3 = P.y[r.srcIdx], sz3 = P.z[r.srcIdx];
      const dx3 = ex3 - sx3, dy3 = ey3 - sy3, dz3 = ez3 - sz3;
      const dist3 = Math.hypot(dx3, dy3, dz3) || 1;
      const archH = 12 + dist3 * 0.16 + r.archLift * 0.4;
      const lenXZ = Math.hypot(dx3, dz3) || 1;
      const nx = -dz3 / lenXZ, nz = dx3 / lenXZ;
      const c1x3 = lerp(sx3, ex3, 0.3) + nx * r.swirl;
      const c1y3 = lerp(sy3, ey3, 0.3) + archH;
      const c1z3 = lerp(sz3, ez3, 0.3) + nz * r.swirl;
      const c2x3 = lerp(sx3, ex3, 0.7) + nx * r.swirl * 0.5;
      const c2y3 = lerp(sy3, ey3, 0.7) + archH * 0.9;
      const c2z3 = lerp(sz3, ez3, 0.7) + nz * r.swirl * 0.5;
      this._project(c1x3, c1y3, c1z3, _c1p);
      this._project(c2x3, c2y3, c2z3, _c2p);
      const bx3 = P.sx[r.dstIdx], by3 = P.sy[r.dstIdx];
      if (localP >= 0.999) {
        this.hop2CurveCache[i] = [s0x, s0y, _c1p[0], _c1p[1], _c2p[0], _c2p[1], bx3, by3];
      } else {
        const u = localP;
        // 部分生长曲线使用 de Casteljau 求值，端点严格落在当前生长位置
        const q0x = lerp(s0x, _c1p[0], u), q0y = lerp(s0y, _c1p[1], u);
        const q1x = lerp(_c1p[0], _c2p[0], u), q1y = lerp(_c1p[1], _c2p[1], u);
        const q2x = lerp(_c2p[0], bx3, u), q2y = lerp(_c2p[1], by3, u);
                const r0x = lerp(q0x, q1x, u), r0y = lerp(q0y, q1y, u);
        const r1x = lerp(q1x, q2x, u), r1y = lerp(q1y, q2y, u);
        this.hop2CurveCache[i] = [s0x, s0y, q0x, q0y, r0x, r0y, lerp(r0x, r1x, u), lerp(r0y, r1y, u)];
      }
    }

    ctx.globalCompositeOperation = 'source-over';
    // 聚光激活时普通 rays / hop2 仅作 8% 弱背景陪衬（不改写 rays 数据与 allStarToStar 结构），突出聚光/连续路径光轨
    const spRayMul = this.spotlight ? 0.08 : 1;
    // 对未出现在前 48 条 1-hop 亮束中的桥接星，补一条极细虚线连接 focal -> 桥接星，保证级联链路完整可读
    const drawnBridges = new Set();
    ctx.globalAlpha = spRayMul;
    ctx.strokeStyle = 'rgba(148,210,255,0.22)';
    ctx.lineWidth = 0.9;
    ctx.setLineDash([3, 4]);
    ctx.beginPath();
    let hasBridgeLink = false;
    for (let i = 0; i < this.hop2Rays.length; i++) {
      const r = this.hop2Rays[i];
      if (r.bridgeIsOneHop || r.srcIdx === this.focalPartIdx || drawnBridges.has(r.srcIdx)) continue;
      drawnBridges.add(r.srcIdx);
      ctx.moveTo(fx, fy);
      ctx.lineTo(P.sx[r.srcIdx], P.sy[r.srcIdx]);
      hasBridgeLink = true;
    }
    if (hasBridgeLink) ctx.stroke();
    ctx.setLineDash([]);
    for (const bi of drawnBridges) {
      ctx.strokeStyle = 'rgba(186,230,253,0.42)';
      ctx.lineWidth = 0.9;
      ctx.beginPath(); ctx.arc(P.sx[bi], P.sy[bi], 3.6, 0, TAU); ctx.stroke();
    }
    ctx.globalAlpha = 1;

    const filter = state.filter;
    ctx.globalAlpha = spRayMul;
    for (let cat = 0; cat < 3; cat++) {
      if (filter !== 'all' && filter !== catKey(cat)) continue;
      ctx.strokeStyle = cat === 0 ? 'rgba(186,230,253,0.36)' : (cat === 1 ? 'rgba(251,191,36,0.36)' : 'rgba(94,234,212,0.36)');
      ctx.lineWidth = 0.85;
      ctx.beginPath();
      let any2 = false;
      for (let i = 0; i < this.hop2Rays.length; i++) {
        if (this.hop2Rays[i].cat !== cat) continue;
        const c = this.hop2CurveCache[i];
        if (!c) continue;
        ctx.moveTo(c[0], c[1]); ctx.bezierCurveTo(c[2], c[3], c[4], c[5], c[6], c[7]);
        any2 = true;
      }
      if (any2) ctx.stroke();
    }
    ctx.globalAlpha = 1;
    // 2-hop 柔和终点星火与微光子
    ctx.globalCompositeOperation = 'lighter';
    for (let i = 0; i < this.hop2Rays.length; i++) {
      const r = this.hop2Rays[i];
      const c = this.hop2CurveCache[i];
      if (!c) continue;
      const st = this._catStyle(r);
      const dim = (filter !== 'all' && filter !== catKey(r.cat) ? 0.14 : 1) * spRayMul;
      const ex = c[6], ey = c[7];
      ctx.globalAlpha = 0.15 * dim;
      ctx.fillStyle = st.dot;
      ctx.beginPath(); ctx.arc(ex, ey, 3.8, 0, TAU); ctx.fill();
      ctx.globalAlpha = 0.5 * dim;
      ctx.beginPath(); ctx.arc(ex, ey, 1.3, 0, TAU); ctx.fill();

      if (i % 2 === 0) {
        const pt = (state.time * r.speed + r.phase) % 1;
        const mt = 1 - pt;
        const px = mt * mt * mt * c[0] + 3 * mt * mt * pt * c[2] + 3 * mt * pt * pt * c[4] + pt * pt * pt * c[6];
        const py = mt * mt * mt * c[1] + 3 * mt * mt * pt * c[3] + 3 * mt * pt * c[5] + pt * pt * pt * c[7];
        ctx.globalAlpha = 0.45 * dim;
        ctx.fillStyle = st.dot;
        ctx.beginPath(); ctx.arc(px, py, 1.05, 0, TAU); ctx.fill();
      }
    }
    ctx.globalAlpha = 1;
    ctx.globalCompositeOperation = 'source-over';

    // 焦点起源光晕
    ctx.globalCompositeOperation = 'lighter';
    const bloom = ctx.createRadialGradient(fx, fy, 0, fx, fy, 78 * smoothProg + 8);
    bloom.addColorStop(0, `rgba(240,250,255,${0.5 * smoothProg})`);
    bloom.addColorStop(0.3, `rgba(120,210,255,${0.2 * smoothProg})`);
    bloom.addColorStop(1, 'rgba(100,180,255,0)');
    ctx.fillStyle = bloom;
    ctx.beginPath(); ctx.arc(fx, fy, 78 * smoothProg + 8, 0, TAU); ctx.fill();

    // 雷达扫描环（650ms ease-out：三维环面扩散波 + 屏幕涟漪双环）
    const radarAge = now - state.radarStart;
    if (radarAge >= 0 && radarAge < RADAR_DURATION_MS) {
      const t = radarAge / RADAR_DURATION_MS;
      const ease = 1 - Math.pow(1 - t, 3);
      const fade = 1 - t;
      // 三维水平扩散波（贴合环面水平面，真实 3D 透视）
      const R3 = 8 + ease * 104;
      ctx.strokeStyle = `rgba(125,211,252,${(fade * 0.46).toFixed(3)})`;
      ctx.lineWidth = 1.4;
      ctx.beginPath();
      for (let k = 0; k <= 56; k++) {
        const a = (k / 56) * TAU;
        this._project(P.x[srcI] + R3 * Math.cos(a), P.y[srcI] + 1.5, P.z[srcI] + R3 * Math.sin(a), _c1p);
        if (k === 0) ctx.moveTo(_c1p[0], _c1p[1]); else ctx.lineTo(_c1p[0], _c1p[1]);
      }
      ctx.stroke();
      // 屏幕正对观察者扩散环 + 内回声环
      const rScr = 10 + ease * 86;
      ctx.strokeStyle = `rgba(224,242,254,${(fade * 0.78).toFixed(3)})`;
      ctx.lineWidth = 1.8;
      ctx.beginPath(); ctx.arc(fx, fy, rScr, 0, TAU); ctx.stroke();
      ctx.strokeStyle = `rgba(56,189,248,${(fade * 0.34).toFixed(3)})`;
      ctx.lineWidth = 1;
      ctx.beginPath(); ctx.arc(fx, fy, rScr * 0.74, 0, TAU); ctx.stroke();
    }

    // 光束底层宽辉光（1-hop）
    for (let cat = 0; cat < 3; cat++) {
      const dim = filter !== 'all' && filter !== catKey(cat);
      ctx.strokeStyle = cat === 0 ? 'rgba(180,228,255,0.22)' : (cat === 1 ? 'rgba(251,191,36,0.18)' : (this.boundaryAlert ? 'rgba(255,77,109,0.18)' : 'rgba(45,212,191,0.2)'));
      ctx.lineWidth = dim ? 3 : 5.5;
      ctx.globalAlpha = (dim ? 0.14 : 1) * spRayMul;
      ctx.beginPath();
      for (let i = 0; i < this.rays.length; i++) {
        const r = this.rays[i];
        if (r.cat !== cat || r.checked) continue;
        const c = this.curveCache[i];
        if (!c) continue;
        ctx.moveTo(c[0], c[1]); ctx.bezierCurveTo(c[2], c[3], c[4], c[5], c[6], c[7]);
      }
      ctx.stroke();
    }
    ctx.globalAlpha = 1;
    ctx.globalCompositeOperation = 'source-over';

    // 1-hop 核心线（1.35–1.45px，琥珀虚线流动、核对后翠绿实线）
    for (let cat = 0; cat < 3; cat++) {
      const dim = filter !== 'all' && filter !== catKey(cat);
      for (const checkedPass of [false, true]) {
        ctx.strokeStyle = cat === 0 ? (dim ? 'rgba(255,255,255,0.16)' : 'rgba(255,255,255,0.92)')
          : (cat === 1 ? (checkedPass ? (dim ? 'rgba(52,211,153,0.18)' : 'rgba(52,211,153,0.92)') : (dim ? 'rgba(251,191,36,0.18)' : 'rgba(251,191,36,0.95)'))
            : (this.boundaryAlert ? (dim ? 'rgba(255,77,109,0.18)' : 'rgba(255,77,109,0.92)') : (dim ? 'rgba(45,212,191,0.16)' : 'rgba(45,212,191,0.92)')));
        ctx.lineWidth = cat === 0 ? 1.35 : 1.45;
        ctx.setLineDash(cat === 1 && !checkedPass ? [6, 5] : []);
        ctx.lineDashOffset = cat === 1 ? -state.time * 26 : 0;
        ctx.globalAlpha = spRayMul;
        ctx.beginPath();
        for (let i = 0; i < this.rays.length; i++) {
          const r = this.rays[i];
          if (r.cat !== cat || (!!r.checked) !== checkedPass) continue;
          const c = this.curveCache[i];
          if (!c) continue;
          ctx.moveTo(c[0], c[1]); ctx.bezierCurveTo(c[2], c[3], c[4], c[5], c[6], c[7]);
        }
        ctx.stroke();
      }
    }
    ctx.setLineDash([]);

    // 1-hop 终点光晕、命中星发光靶环、行进光子、强调脉冲
    ctx.globalCompositeOperation = 'lighter';
    const pulseElapsed = (now - state.pulseStart) / 1000;
    for (let i = 0; i < this.rays.length; i++) {
      const r = this.rays[i];
      const c = this.curveCache[i];
      if (!c) continue;
      const st = this._catStyle(r);
      const dim = (filter !== 'all' && filter !== catKey(r.cat)) || !!this.spotlight;
      ctx.globalAlpha = dim ? 0.08 : 1;
      const ex = c[6], ey = c[7];
      ctx.fillStyle = st.glow;
      ctx.beginPath(); ctx.arc(ex, ey, r.featured ? 8.2 : 5.8, 0, TAU); ctx.fill();
      ctx.fillStyle = st.dot;
      ctx.beginPath(); ctx.arc(ex, ey, r.featured ? 2.7 : 2.1, 0, TAU); ctx.fill();

      ctx.strokeStyle = st.core;
      ctx.lineWidth = r.featured ? 1.2 : 1;
      ctx.globalAlpha = this.spotlight ? 0.08 : (dim ? 0.14 : (r.featured ? 0.92 : 0.52));
      ctx.beginPath(); ctx.arc(ex, ey, r.featured ? 5.8 : 4.3, 0, TAU); ctx.stroke();
      if (r.featured && !dim) {
        ctx.globalAlpha = 0.18;
        ctx.beginPath(); ctx.arc(ex, ey, 9.2, 0, TAU); ctx.stroke();
      }
      ctx.globalAlpha = this.spotlight ? 0.08 : (dim ? 0.12 : 1);

      const photons = r.cat === 0 ? 2 : 1;
      for (let k = 0; k < photons; k++) {
        const pt = (state.time * r.speed + r.phase + k * 0.5) % 1;
        const mt = 1 - pt;
        const px = mt * mt * mt * c[0] + 3 * mt * mt * pt * c[2] + 3 * mt * pt * pt * c[4] + pt * pt * pt * c[6];
        const py = mt * mt * mt * c[1] + 3 * mt * mt * pt * c[3] + 3 * mt * pt * pt * c[5] + pt * pt * pt * c[7];
        ctx.fillStyle = r.cat === 1
          ? (r.checked ? 'rgba(110,231,183,0.95)' : 'rgba(255,224,140,0.95)')
          : (r.cat === 2 ? st.dot : 'rgba(255,255,255,0.92)');
        ctx.beginPath(); ctx.arc(px, py, 1.6, 0, TAU); ctx.fill();
      }

      if (i === state.pulseRay && pulseElapsed < 2.4) {
        const wave = (pulseElapsed % 0.9) / 0.9;
        ctx.globalAlpha = 1;
        ctx.strokeStyle = `rgba(125,211,252,${(1 - wave) * 0.95})`;
        ctx.lineWidth = 2.4;
        ctx.beginPath();
        ctx.moveTo(c[0], c[1]); ctx.bezierCurveTo(c[2], c[3], c[4], c[5], c[6], c[7]);
        ctx.stroke();
        ctx.strokeStyle = `rgba(125,211,252,${(1 - wave) * 0.85})`;
        ctx.lineWidth = 1.8;
        ctx.beginPath(); ctx.arc(ex, ey, 6 + wave * 26, 0, TAU); ctx.stroke();
        ctx.fillStyle = 'rgba(56,189,248,0.28)';
        ctx.beginPath(); ctx.arc(ex, ey, 12, 0, TAU); ctx.fill();
      }
    }
    ctx.globalAlpha = 1;
    ctx.globalCompositeOperation = 'source-over';

    if (state.hoverRay >= 0 && state.hoverRay < this.curveCache.length && this.curveCache[state.hoverRay]) {
      const hc = this.curveCache[state.hoverRay];
      ctx.strokeStyle = 'rgba(255,255,255,0.85)';
      ctx.lineWidth = 2;
      ctx.beginPath(); ctx.moveTo(hc[0], hc[1]); ctx.bezierCurveTo(hc[2], hc[3], hc[4], hc[5], hc[6], hc[7]); ctx.stroke();
    }

    // 5.8) 聚光真实光束与聚光星点（独立叠层，不改写 rays；孤岛 spotlight.beams 为空时只亮星、绝不画虚构边）
    if (this.spotlight) {
      const sp = this.spotlight;
      const tones = {
        amber: { core: 'rgba(251,191,36,0.96)', glow: 'rgba(251,191,36,0.22)', dot: '#fde68a', ring: 'rgba(251,191,36,0.72)' },
        cyan: { core: 'rgba(45,212,191,0.96)', glow: 'rgba(45,212,191,0.22)', dot: '#7ef0df', ring: 'rgba(45,212,191,0.72)' },
        blue: { core: 'rgba(125,211,252,0.97)', glow: 'rgba(56,189,248,0.24)', dot: '#e0f2fe', ring: 'rgba(125,211,252,0.78)' }
      };
      const tone = tones[sp.tone] || tones.amber;
      const spCurves = [];
      for (let i = 0; i < sp.beams.length; i++) {
        const b = sp.beams[i];
        if (!P.active[b.srcIdx] || !P.active[b.dstIdx]) { spCurves.push(null); continue; }
        if (P.nodeId[b.srcIdx] !== b.sourceId || P.nodeId[b.dstIdx] !== b.targetId) { spCurves.push(null); continue; }
        const sx3 = P.x[b.srcIdx], sy3 = P.y[b.srcIdx], sz3 = P.z[b.srcIdx];
        const ex3 = P.x[b.dstIdx], ey3 = P.y[b.dstIdx], ez3 = P.z[b.dstIdx];
        const dx3 = ex3 - sx3, dy3 = ey3 - sy3, dz3 = ez3 - sz3;
        const dist3 = Math.hypot(dx3, dy3, dz3) || 1;
        const lenXZ = Math.hypot(dx3, dz3) || 1;
        const nx = -dz3 / lenXZ, nz = dx3 / lenXZ;
        const archH = 20 + dist3 * 0.24 + b.archLift;
        const pullIn = dist3 > 165 ? 0.88 : 1.0;
        const c1x3 = lerp(sx3, ex3, 0.28) * pullIn + nx * b.swirl;
        const c1y3 = lerp(sy3, ey3, 0.28) + archH * 0.90;
        const c1z3 = lerp(sz3, ez3, 0.28) * pullIn + nz * b.swirl;
        const c2x3 = lerp(sx3, ex3, 0.72) * pullIn + nx * b.swirl * 0.65;
        const c2y3 = lerp(sy3, ey3, 0.72) + archH * 0.92;
        const c2z3 = lerp(sz3, ez3, 0.72) * pullIn + nz * b.swirl * 0.65;
        this._project(c1x3, c1y3, c1z3, _c1p);
        this._project(c2x3, c2y3, c2z3, _c2p);
        spCurves.push([P.sx[b.srcIdx], P.sy[b.srcIdx], _c1p[0], _c1p[1], _c2p[0], _c2p[1], P.sx[b.dstIdx], P.sy[b.dstIdx]]);
      }

      if (spCurves.length) {
        ctx.globalCompositeOperation = 'lighter';
        if (sp.hasCustomColors) {
          ctx.lineWidth = 6.5;
          for (let i = 0; i < spCurves.length; i++) {
            const c = spCurves[i];
            if (!c) continue;
            ctx.strokeStyle = sp.beams[i].style ? sp.beams[i].style.glow : tone.glow;
            ctx.beginPath(); ctx.moveTo(c[0], c[1]); ctx.bezierCurveTo(c[2], c[3], c[4], c[5], c[6], c[7]); ctx.stroke();
          }
        } else {
          ctx.strokeStyle = tone.glow;
          ctx.lineWidth = 6.5;
          ctx.beginPath();
          for (const c of spCurves) {
            if (!c) continue;
            ctx.moveTo(c[0], c[1]); ctx.bezierCurveTo(c[2], c[3], c[4], c[5], c[6], c[7]);
          }
          ctx.stroke();
        }

        ctx.globalCompositeOperation = 'source-over';
        if (sp.hasCustomColors) {
          ctx.lineWidth = 2.0;
          for (let i = 0; i < spCurves.length; i++) {
            const c = spCurves[i];
            if (!c) continue;
            ctx.strokeStyle = sp.beams[i].style ? sp.beams[i].style.core : tone.core;
            ctx.beginPath(); ctx.moveTo(c[0], c[1]); ctx.bezierCurveTo(c[2], c[3], c[4], c[5], c[6], c[7]); ctx.stroke();
          }
        } else {
          ctx.strokeStyle = tone.core;
          ctx.lineWidth = 1.85;
          ctx.beginPath();
          for (const c of spCurves) {
            if (!c) continue;
            ctx.moveTo(c[0], c[1]); ctx.bezierCurveTo(c[2], c[3], c[4], c[5], c[6], c[7]);
          }
          ctx.stroke();
        }

        ctx.globalCompositeOperation = 'lighter';
        for (let i = 0; i < spCurves.length; i++) {
          const c = spCurves[i];
          if (!c) continue;
          const b = sp.beams[i];
          ctx.fillStyle = b.style ? b.style.dot : tone.dot;
          ctx.beginPath(); ctx.arc(c[6], c[7], 2.6, 0, TAU); ctx.fill();
          const pt = (state.time * b.speed + b.phase) % 1;
          const mt = 1 - pt;
          const px = mt * mt * mt * c[0] + 3 * mt * mt * pt * c[2] + 3 * mt * pt * pt * c[4] + pt * pt * pt * c[6];
          const py = mt * mt * mt * c[1] + 3 * mt * mt * pt * c[3] + 3 * mt * pt * pt * c[5] + pt * pt * pt * c[7];
          ctx.fillStyle = '#ffffff';
          ctx.beginPath(); ctx.arc(px, py, 1.55, 0, TAU); ctx.fill();
        }
        ctx.globalCompositeOperation = 'source-over';
      }

      // 聚光星点高亮环（支持分层自定义点色；无自定义色时沿用原靶环/彩色环）
      ctx.globalCompositeOperation = 'lighter';
      for (const idx of sp.starIndices) {
        if (!P.active[idx]) continue;
        const st = sp.starStyles ? sp.starStyles.get(idx) : null;
        if (st) {
          ctx.fillStyle = st.glow;
          ctx.beginPath(); ctx.arc(P.sx[idx], P.sy[idx], 13.5, 0, TAU); ctx.fill();
          ctx.strokeStyle = st.ring;
          ctx.lineWidth = 1.6;
          ctx.beginPath(); ctx.arc(P.sx[idx], P.sy[idx], 6.8, 0, TAU); ctx.stroke();
          ctx.fillStyle = st.dot;
          ctx.beginPath(); ctx.arc(P.sx[idx], P.sy[idx], 2.6, 0, TAU); ctx.fill();
        } else {
          ctx.strokeStyle = sp.beams.length ? 'rgba(224,242,254,0.42)' : tone.ring;
          ctx.lineWidth = sp.beams.length ? 1.0 : 1.35;
          ctx.beginPath(); ctx.arc(P.sx[idx], P.sy[idx], sp.beams.length ? 5.4 : 6.8, 0, TAU); ctx.stroke();
          if (!sp.beams.length) {
            ctx.fillStyle = tone.dot;
            ctx.beginPath(); ctx.arc(P.sx[idx], P.sy[idx], 2.1, 0, TAU); ctx.fill();
          }
        }
      }
      ctx.globalCompositeOperation = 'source-over';
    }

    // 焦点准星（双层外环 + 中心亮核：抽屉开/关都保留星体焦点环，绝不重复文字）
    ctx.strokeStyle = 'rgba(255,255,255,0.38)';
    ctx.lineWidth = 1;
    ctx.beginPath(); ctx.arc(fx, fy, 12, state.time * 0.8, state.time * 0.8 + Math.PI * 1.35); ctx.stroke();
    ctx.strokeStyle = '#ffffff';
    ctx.lineWidth = 1.4;
    ctx.beginPath(); ctx.arc(fx, fy, 7.5, 0, TAU); ctx.stroke();
    ctx.fillStyle = '#ffffff';
    ctx.beginPath(); ctx.arc(fx, fy, 2.5, 0, TAU); ctx.fill();

    // 6) 模块无框路牌定位与避让（避开顶栏、焦点胶囊、控制丸、抽屉与飞入提示丸）
    const signAnchorDots = [];
    const projTmp = [0, 0, 0, 0], projTmp2 = [0, 0, 0, 0];
    for (let s = 0; s < S; s++) {
      const sec = this.sectors[s];
      const um = (sec.uStart + sec.uEnd) * 0.5;
      const rIn = R_MAJOR + R_MINOR * 1.08;
      const rOut = R_MAJOR + R_MINOR * 1.42;
      this._project(rIn * Math.cos(um), 4, rIn * Math.sin(um), projTmp);
      const xIn = projTmp[0], yIn = projTmp[1];
      this._project(rOut * Math.cos(um), 4, rOut * Math.sin(um), projTmp2);
      signAnchorDots.push({ s, xIn, yIn, xOut: projTmp2[0], yOut: projTmp2[1], depth: projTmp2[2] });
    }

    const minSignY = state.flyInSector >= 0 ? 108 : 64, maxSignBottom = H - 48;
    const legendRect = { x: 12, y: H - 36, w: 340, h: 34 };
    const drawerRect = this.drawerOpen ? { x: W - 16 - 392 - 10, y: 56, w: 408, h: H - 70 } : { x: -9999, y: -9999, w: 0, h: 0 };
    const flyPillRect = state.flyInSector >= 0 ? { x: W * 0.5 - 270, y: 58, w: 540, h: 40 } : { x: -9999, y: -9999, w: 0, h: 0 };
    const signRects = [];
    for (const a of signAnchorDots) {
      const el = this.roadsignEls[a.s];
      const w = el.offsetWidth || 100, h = el.offsetHeight || 24;
      const dx = a.xOut - this.projCX, dy = a.yOut - this.projCY;
      const len = Math.hypot(dx, dy) || 1;
      const ux = dx / len, uy = dy / len;
      let rx, ry;
      if (Math.abs(ux) < 0.42) {
        rx = a.xOut - w / 2;
        ry = uy < 0 ? a.yOut - h - 18 : a.yOut + 18;
      } else {
        rx = ux >= 0 ? a.xOut + 14 : a.xOut - w - 14;
        ry = a.yOut - h / 2 + uy * 14;
      }
      const r = clampRect({ x: rx, y: ry, w, h }, W, minSignY, maxSignBottom);
      r.s = a.s; r.ax = a.xOut; r.ay = a.yOut; r.depth = a.depth; r.rimX = a.xIn; r.rimY = a.yIn;
      signRects.push(r);
    }
    const avoidFixed = (r) => {
      if (tcVisible) pushRectOutOf(r, calloutRect, 12);
      pushRectOutOf(r, legendRect, 10);
      pushRectOutOf(r, ctrlRectSafe, 8);
      pushRectOutOf(r, drawerRect, 8);
      pushRectOutOf(r, flyPillRect, 8);
      clampRect(r, W, minSignY, maxSignBottom);
    };
    for (let iter = 0; iter < 10; iter++) {
      for (const r of signRects) avoidFixed(r);
      for (let i = 0; i < signRects.length; i++) {
        for (let j = i + 1; j < signRects.length; j++) {
          const A = signRects[i], B = signRects[j];
          if (!rectsOverlap(A, B, 8)) continue;
          const overlapY = Math.min(A.y + A.h, B.y + B.h) - Math.max(A.y, B.y);
          const topOne = A.y <= B.y ? A : B, botOne = topOne === A ? B : A;
          topOne.y -= overlapY / 2 + 4; botOne.y += overlapY / 2 + 4;
          clampRect(topOne, W, minSignY, maxSignBottom); clampRect(botOne, W, minSignY, maxSignBottom);
          avoidFixed(topOne); avoidFixed(botOne);
        }
      }
    }
    for (const r of signRects) {
      const el = this.roadsignEls[r.s];
      if (!el) continue;
      el.style.transform = `translate(${Math.round(r.x)}px, ${Math.round(r.y)}px)`;
      el.classList.toggle('active', r.s === state.selectedSector);
      el.style.opacity = state.flyInSector >= 0 && r.s !== state.flyInSector ? '0.52' : '1';
      el.style.zIndex = r.depth > 0 ? '6' : '4';
      const midX = (r.rimX + r.ax) * 0.5, midY = (r.rimY + r.ay) * 0.5;
      ctx.strokeStyle = `rgba(${this.sectors[r.s].rgb0[0]},${this.sectors[r.s].rgb0[1]},${this.sectors[r.s].rgb0[2]},0.28)`;
      ctx.lineWidth = 1;
      ctx.beginPath(); ctx.moveTo(midX, midY); ctx.lineTo(r.ax, r.ay); ctx.stroke();
      ctx.fillStyle = `rgba(${this.sectors[r.s].rgb0[0]},${this.sectors[r.s].rgb0[1]},${this.sectors[r.s].rgb0[2]},0.65)`;
      ctx.beginPath(); ctx.arc(r.ax, r.ay, 1.6, 0, TAU); ctx.fill();
    }

    // 7) 命中星微标签（最多 5 个，11px 等宽完整名称不截断，带防碰撞推挤）
    if (smoothProg > 0.72) {
      const labelAlpha = clamp((smoothProg - 0.72) / 0.28, 0, 1);
      ctx.save();
      ctx.font = '500 11px "SF Mono", "JetBrains Mono", Menlo, monospace';
      ctx.textBaseline = 'middle';
      const placedTags = signRects.map(sr => ({ x: sr.x - 4, y: sr.y - 3, w: sr.w + 8, h: sr.h + 6 }));
      if (tcVisible) placedTags.push({ x: calloutRect.x - 6, y: calloutRect.y - 6, w: calloutRect.w + 12, h: calloutRect.h + 12 });
      placedTags.push(legendRect, ctrlRectSafe, flyPillRect);
      if (this.drawerOpen) placedTags.push(drawerRect);

      const featIndices = [];
      for (let i = 0; i < this.rays.length; i++) {
        if (filter !== 'all' && filter !== catKey(this.rays[i].cat)) continue;
        if (this.rays[i].featured) featIndices.push(i);
      }
      if (filter !== 'all' && featIndices.length < 4) {
        for (let i = 0; i < this.rays.length && featIndices.length < 4; i++) {
          if (filter === catKey(this.rays[i].cat) && featIndices.indexOf(i) < 0) featIndices.push(i);
        }
      }

      for (const ri of featIndices.slice(0, 4)) {
        const r = this.rays[ri];
        const end = this.curveEndCache[ri];
        if (!end) continue;
        const ex = end[0], ey = end[1];
        const st = this._catStyle(r);
        const txt = r.shortLabel || String(r.tipName || '').replace(/^symbol:/, '');
        if (!txt) continue;
        const tw = Math.ceil(ctx.measureText(txt).width);
        const bw = tw + 16, bh = 18;
        const vx = ex - this.projCX, vy = ey - this.projCY;
        const vlen = Math.hypot(vx, vy) || 1;
        const rightSide = vx >= -15;
        // 尽量向外缘深空偏移，避开焦点星爆最亮区
        const nearBurst = Math.hypot(ex - fx, ey - fy) < 92;
        const padX = nearBurst ? 42 : 20;
        let bx = rightSide ? (Math.max(ex, nearBurst ? fx + 24 : ex) + padX) : (ex - padX - bw);
        let by = ey - bh / 2 + (vy / vlen) * 14;
        bx = clamp(bx, 12, Math.max(12, W - bw - 12));
        by = clamp(by, minSignY, Math.max(minSignY, H - 52 - bh));

        const tagRect = { x: bx, y: by, w: bw, h: bh };
        for (let pass = 0; pass < 6; pass++) {
          let hit = null;
          for (const ob of placedTags) { if (ob.w > 0 && rectsOverlap(tagRect, ob, 9)) { hit = ob; break; } }
          if (!hit) break;
          pushRectOutOf(tagRect, hit, 10);
          clampRect(tagRect, W, minSignY, Math.max(minSignY, H - 52));
        }
        const nearX = clamp(ex, tagRect.x, tagRect.x + tagRect.w);
        const nearY = clamp(ey, tagRect.y, tagRect.y + tagRect.h);
        if (Math.hypot(nearX - ex, nearY - ey) > 140) continue;
        placedTags.push(tagRect);

        // 无框光学标注：与星环路牌一致，去黑底去硬边框，只留发丝引线 + 柔光星点 + 深空暗边浮光字
        const dotX = tagRect.x + 5;
        const anchorY = tagRect.y + tagRect.h * 0.5;
        const lineEndX = ex < tagRect.x ? (dotX - 4) : (ex > tagRect.x + tagRect.w ? (tagRect.x + tagRect.w + 3) : nearX);
        ctx.strokeStyle = st.core;
        ctx.globalAlpha = labelAlpha * 0.42;
        ctx.lineWidth = 0.9;
        ctx.beginPath(); ctx.moveTo(ex, ey); ctx.lineTo(lineEndX, anchorY); ctx.stroke();

        // 柔和星点外晕 + 核心点
        ctx.globalAlpha = labelAlpha * 0.35;
        ctx.fillStyle = st.dot;
        ctx.beginPath(); ctx.arc(dotX, anchorY, 4.5, 0, TAU); ctx.fill();
        ctx.globalAlpha = labelAlpha;
        ctx.beginPath(); ctx.arc(dotX, anchorY, 2.1, 0, TAU); ctx.fill();

        // 无边框暗雾描边浮光文字（即使星光掠过文字下方依然清晰，同时零盒子感）
        ctx.save();
        ctx.globalAlpha = labelAlpha * 0.95;
        ctx.lineJoin = 'round';
        ctx.lineWidth = 3.2;
        ctx.strokeStyle = 'rgba(4, 6, 10, 0.88)';
        ctx.shadowColor = 'rgba(3, 5, 9, 0.96)';
        ctx.shadowBlur = 8;
        ctx.strokeText(txt, tagRect.x + 12, anchorY + 0.5);
        ctx.shadowBlur = 0;
        ctx.fillStyle = '#e2effc';
        ctx.fillText(txt, tagRect.x + 12, anchorY + 0.5);
        ctx.restore();
      }
      ctx.restore();
    }

    // 8) 引线：抽屉关闭时 45° 全引线连向左下焦点胶囊；抽屉打开时退化为焦点星旁 subtle 45° 短刻度
    const rc = this.riskLevel === 'high' ? [255, 77, 109] : (this.riskLevel === 'mid' ? [251, 191, 36] : [16, 185, 129]);
    if (tcVisible) {
      this._leaderMode = 'card';
      const cardL = calloutRect.x, cardT = calloutRect.y, cardR = calloutRect.x + calloutRect.w;
      ctx.save();
      ctx.strokeStyle = `rgba(${rc[0]},${rc[1]},${rc[2]},0.88)`;
      ctx.lineWidth = 1.35;
      let attachX, attachY, kx, ky;
      if (fy < cardT - 8) {
        attachY = cardT;
        kx = fx - (cardT - fy);
        ky = cardT;
        attachX = clamp(Math.min(kx - 28, cardR - 12), cardL + 22, cardR - 12);
      } else {
        attachX = cardR;
        attachY = cardT + 22;
        const run = clamp(attachY - fy, -90, 90);
        kx = fx + (attachY > fy ? -Math.abs(run) : Math.abs(run));
        ky = fy + run;
      }
      ctx.beginPath();
      ctx.moveTo(fx, fy);
      ctx.lineTo(kx, ky);
      ctx.lineTo(attachX, attachY);
      ctx.stroke();
      ctx.fillStyle = `rgba(${rc[0]},${rc[1]},${rc[2]},1)`;
      ctx.fillRect(attachX - 2, attachY - 2, 4, 4);
      ctx.restore();
    } else {
      this._leaderMode = 'tick';
      ctx.save();
      ctx.strokeStyle = `rgba(${rc[0]},${rc[1]},${rc[2]},0.52)`;
      ctx.lineWidth = 1.15;
      ctx.beginPath();
      ctx.moveTo(fx - 13, fy + 13);
      ctx.lineTo(fx - 28, fy + 28);
      ctx.lineTo(fx - 38, fy + 28);
      ctx.stroke();
      ctx.fillStyle = `rgba(${rc[0]},${rc[1]},${rc[2]},0.75)`;
      ctx.fillRect(fx - 40, fy + 26, 3, 3);
      ctx.restore();
    }
  }

  /* ================= 鼠标交互：拖拽 / 缩放 / 悬停 / 点选 / 双击飞入 ================= */

  _filterDimRay(r) {
    return !r || (this.view.filter !== 'all' && this.view.filter !== catKey(r.cat));
  }

  _showTip(mx, my, color, name, kind, titleText) {
    const tip = this.canvasTip;
    tip.innerHTML = `<span class="tip-dot" style="background:${color};"></span><span class="tip-sym">${escapeHtml(name)}</span><span class="tip-kind">${escapeHtml(kind)}</span>`;
    tip.title = titleText || name;
    tip.classList.add('show');
    const tw = tip.offsetWidth || 200, th = tip.offsetHeight || 28;
    const tx = clamp(mx + 14, 8, Math.max(8, this.stageW - tw - 8));
    const ty = clamp(my - th - 12, 62, Math.max(62, this.stageH - th - 10));
    tip.style.transform = `translate(${Math.round(tx)}px, ${Math.round(ty)}px)`;
  }

  hideTip() {
    this.canvasTip.classList.remove('show');
  }

  _pickTargetAt(mx, my, rayRadius = 13, starRadius = 20) {
    const P = this.P;
    let bestR = -1, bestRD = rayRadius * rayRadius;
    for (let i = 0; i < this.curveEndCache.length; i++) {
      const end = this.curveEndCache[i];
      if (!end || this._filterDimRay(this.rays[i])) continue;
      const ddx = end[0] - mx, ddy = end[1] - my;
      const d2 = ddx * ddx + ddy * ddy;
      if (d2 < bestRD) { bestRD = d2; bestR = i; }
    }
    if (bestR >= 0 && this.rays[bestR]) {
      return { kind: 'ray', rayIdx: bestR, starIdx: this.rays[bestR].dstIdx, nodeId: this.rays[bestR].otherId };
    }

    let best = -1, bestD = starRadius * starRadius;
    for (let i = 0; i < this.activeCount; i++) {
      if (!P.active[i] || P.ambient[i] || !P.nodeId[i]) continue;
      const d2 = (P.sx[i] - mx) ** 2 + (P.sy[i] - my) ** 2;
      if (d2 < bestD) { bestD = d2; best = i; }
    }
    if (best >= 0) {
      return { kind: 'star', starIdx: best, nodeId: P.nodeId[best] };
    }
    return null;
  }

  _bindMouse() {
    const canvas = this.canvas;
    let dragging = false, dragMoved = 0, lastX = 0, lastY = 0;

    canvas.addEventListener('pointerleave', () => {
      this.view.hoverRay = -1; this.view.hoverP = -1; this.hideTip();
    });

    canvas.addEventListener('pointerdown', (e) => {
      if (!this.visible || e.button !== 0) return;
      dragging = true; dragMoved = 0;
      lastX = e.clientX; lastY = e.clientY;
      canvas.classList.add('dragging');
      try { canvas.setPointerCapture(e.pointerId); } catch (err) {}
    });

    canvas.addEventListener('pointermove', (e) => {
      if (!this.visible || !this.model) return;
      const rect = canvas.getBoundingClientRect();
      const mx = e.clientX - rect.left, my = e.clientY - rect.top;
      const P = this.P;
      if (dragging) {
        const dx = e.clientX - lastX, dy = e.clientY - lastY;
        dragMoved += Math.abs(dx) + Math.abs(dy);
        lastX = e.clientX; lastY = e.clientY;
        this.hideTip();
        this.view.yaw += dx * 0.0058;
        this.view.targetYaw = this.view.yaw;
        this.view.pitch = clamp(this.view.pitch + dy * 0.0042, 0.35, 1.28);
        this.view.targetPitch = this.view.pitch;
        this.view.spinHoldUntil = this.view.flyInSector >= 0 ? (performance.now() + 1e9) : (performance.now() + 3500);
        this.view.hoverP = -1;
      } else {
        const hit = this._pickTargetAt(mx, my, 12, 13);
        if (hit && hit.kind === 'ray') {
          const r = this.rays[hit.rayIdx];
          this.view.hoverRay = hit.rayIdx;
          this.view.hoverP = -1;
          const extra = r.confidence != null ? ` · 置信度 ${Math.round(r.confidence * 100)}%` : '';
          this._showTip(mx, my, this._catStyle(r).dot, r.tipName, (r.checked ? '已核对 · ' : '') + r.tipKind + extra,
            `${r.fullLabel || r.tipName}\n${r.fileLine || ''}\n${r.reasonZh || ''}${r.rawReason ? ' (' + r.rawReason + ')' : ''}\n单击聚焦 · 双击飞入`);
          canvas.style.cursor = 'pointer';
        } else if (hit) {
          this.view.hoverRay = -1;
          this.view.hoverP = hit.starIdx;
          const node = this.model.nodesById.get(hit.nodeId) || (this.focalNode && this.focalNode.id === hit.nodeId ? this.focalNode : null);
          const sec = this.sectors[P.sector[hit.starIdx]];
          if (node) {
            this._showTip(mx, my, sec ? sec.c0 : '#7dd3fc', node.name, `${node.kindLabel} · ${node.sectorLabel || (sec && sec.label) || ''}`,
              `${node.fullLabel || node.name}\n${node.file || ''}${node.line ? ':' + node.line : ''}\n单击聚焦 · 双击飞入`);
          } else {
            this._showTip(mx, my, sec ? sec.c0 : '#7dd3fc', hit.nodeId, (sec && sec.label) || '');
          }
          canvas.style.cursor = 'pointer';
        } else {
          this.view.hoverRay = -1;
          this.view.hoverP = -1;
          this.hideTip();
          canvas.style.cursor = 'grab';
        }
      }
    });

    const endDrag = (e) => {
      if (!dragging) return;
      dragging = false;
      canvas.classList.remove('dragging');
      try { canvas.releasePointerCapture(e.pointerId); } catch (err) {}
      if (dragMoved < 5 && this.visible && this.model) {
        const rect = canvas.getBoundingClientRect();
        const mx = e.clientX - rect.left, my = e.clientY - rect.top;
        const hit = this._pickTargetAt(mx, my, 13, 20);
        if (hit) {
          this.view.hoverRay = -1;
          this.view.hoverP = -1;
          this.hideTip();
          this.onSelectNode(hit.nodeId, { source: hit.kind, flyIn: false });
        }
      }
    };
    canvas.addEventListener('pointerup', endDrag);
    canvas.addEventListener('pointercancel', () => { dragging = false; canvas.classList.remove('dragging'); });

    // 双击星体：先同步焦点分析（不重置镜头），再执行 1.88 电影级飞入缩放
    canvas.addEventListener('dblclick', (e) => {
      if (!this.visible || !this.model) return;
      e.preventDefault();
      const rect = canvas.getBoundingClientRect();
      const mx = e.clientX - rect.left, my = e.clientY - rect.top;
      const hit = this._pickTargetAt(mx, my, 14, 24);
      if (!hit) return;
      const nodeId = hit.nodeId;
      this.view.hoverRay = -1; this.view.hoverP = -1;
      this.hideTip();
      this.onSelectNode(nodeId, { source: 'flyin', flyIn: true });
      // setFocus 同步执行完毕后，重新解析该真实节点的实体星索引，再驱动飞入相机
      let starIdx = this.starIndexByNodeId.get(nodeId);
      const P = this.P;
      if (starIdx == null || !P.active[starIdx] || P.nodeId[starIdx] !== nodeId) starIdx = hit.starIdx;
      if (starIdx != null && P.active[starIdx]) {
        this.flyInToStar(starIdx, nodeId);
      }
    });

    canvas.addEventListener('wheel', (e) => {
      if (!this.visible) return;
      e.preventDefault();
      this.view.targetZoom = clamp(this.view.targetZoom * (e.deltaY > 0 ? 0.93 : 1.07), 0.62, 2.4);
      if (this.view.flyInSector < 0) this.view.spinHoldUntil = performance.now() + 2500;
    }, { passive: false });
  }

  /** 自动化测试只读快照：验证每条 1-hop 光束星对星绑定、环境星丛、2-hop 级联、聚光真实端点、抽屉位移与飞入状态 */
  getDebug() { return this.getDebugInfo(); }

  getDebugInfo() {
    const P = this.P;
    let allStarToStar = this.focalPartIdx >= 0 && P.nodeId[this.focalPartIdx] === (this.focalNode && this.focalNode.id);
    for (const r of this.rays) {
      if (P.nodeId[r.srcIdx] !== (this.focalNode && this.focalNode.id) || P.nodeId[r.dstIdx] !== r.otherId) {
        allStarToStar = false;
        break;
      }
      if (P.ambient[r.srcIdx] || P.ambient[r.dstIdx]) {
        allStarToStar = false;
        break;
      }
    }
    let spotlightStarToStar = true;
    const sp = this.spotlight;
    const spotlightEndpoints = [];
    if (sp) {
      for (const b of sp.beams) {
        const ok = P.active[b.srcIdx] && P.active[b.dstIdx] && !P.ambient[b.srcIdx] && !P.ambient[b.dstIdx]
          && P.nodeId[b.srcIdx] === b.sourceId && P.nodeId[b.dstIdx] === b.targetId;
        if (!ok) spotlightStarToStar = false;
        spotlightEndpoints.push({
          source: b.sourceId, target: b.targetId,
          srcNodeId: P.nodeId[b.srcIdx], dstNodeId: P.nodeId[b.dstIdx],
          srcIdx: b.srcIdx, dstIdx: b.dstIdx,
          srcScreen: [P.sx[b.srcIdx], P.sy[b.srcIdx]], dstScreen: [P.sx[b.dstIdx], P.sy[b.dstIdx]]
        });
      }
    }
    let hop2Valid = true;
    for (const r of this.hop2Rays) {
      if (!P.active[r.srcIdx] || !P.active[r.dstIdx] || P.ambient[r.srcIdx] || P.ambient[r.dstIdx] || P.nodeId[r.dstIdx] !== r.otherId) {
        hop2Valid = false;
        break;
      }
    }
    const now = performance.now();
    const radarAgeMs = now - this.view.radarStart;
    const focalSec = this.view.flyInSector >= 0 ? this.view.flyInSector : -1;
    return {
      sectorCount: this.sectors.length,
      sectorLabels: this.sectors.map(s => s.label),
      sectorShortLabels: this.sectors.map(s => s.shortLabel || s.label),
      roadsignCount: this.roadsignEls.length,
      activeParticleCount: this.activeCount,
      totalCapacity: this.P.x.length,
      rayCount: this.rays.length,
      featuredCount: this.rays.filter(r => r.featured).length,
      focalNodeId: this.focalNode ? this.focalNode.id : null,
      focalPartIdx: this.focalPartIdx,
      allStarToStar,
      focalScreen: P.active[this.focalPartIdx] ? [P.sx[this.focalPartIdx], P.sy[this.focalPartIdx]] : null,
      starScreen: this.rays.slice(0, 16).map(r => ({ otherId: r.otherId, x: P.sx[r.dstIdx], y: P.sy[r.dstIdx], catKey: r.catKey })),
      rayTargets: this.rays.map(r => ({ otherId: r.otherId, dstIdx: r.dstIdx, nodeIdAtDst: P.nodeId[r.dstIdx], cat: r.catKey })),
      // Track 2 观测指标
      referenceOrbitCircles: 0,
      drawerOpen: this.drawerOpen,
      stageW: this.stageW,
      stageH: this.stageH,
      projCX: this.projCX,
      projCY: this.projCY,
      centerRatio: this._cxRatio,
      expectedClosedCenter: this.stageW * 0.50,
      expectedOpenCenter: this.stageW * 0.395,
      ambientChordCount: this.ambientWeb.length,
      ambientPhotonCount: this.ambientPhotons.length,
      hop2Count: this.hop2Rays.length,
      hop2RayCount: this.hop2Rays.length,
      hop2Valid,
      spotlightActive: !!sp,
      spotlightKind: sp ? sp.kind : null,
      spotlightLabel: sp ? sp.label : '',
      spotlightTone: sp ? sp.tone : null,
      spotlightBeamCount: sp ? sp.beams.length : 0,
      spotlightStarCount: sp ? sp.starIndices.size : 0,
      spotlightNodeIds: sp ? Array.from(sp.protectedIds) : [],
      spotlightStarIds: sp ? Array.from(sp.starIndices).map(i => P.nodeId[i]) : [],
      spotlightEndpoints,
      spotlightStarToStar,
      spotlightColoredStarCount: sp && sp.starStyles ? sp.starStyles.size : 0,
      spotlightColoredBeamCount: sp ? sp.beams.filter(b => b.style).length : 0,
      sectorDepWeights: this.sectors.map(s => Number((s.depWeight || 0).toFixed(4))),
      hop2Sample: this.hop2Rays.slice(0, 16).map(r => ({ srcIdx: r.srcIdx, dstIdx: r.dstIdx, viaId: r.viaId, otherId: r.otherId, srcNodeId: P.nodeId[r.srcIdx], dstNodeId: P.nodeId[r.dstIdx] })),
      radarActive: radarAgeMs >= 0 && radarAgeMs < RADAR_DURATION_MS,
      radarAgeMs,
      radarDurationMs: RADAR_DURATION_MS,
      radarEmitCount: this.radarEmitCount,
      flyIn: this.view.flyInSector >= 0,
      flyInSector: this.view.flyInSector,
      flyInLabel: this.flyInLabel,
      zoom: this.view.zoom,
      targetZoom: this.view.targetZoom,
      nonTargetSectorAlphaFactor: focalSec >= 0 ? 0.26 : 1,
      sectorDimFactors: Array.from(this._secDim.slice(0, this.sectors.length)).map(v => Number(v.toFixed(3))),
      hubReliefMax: this.activeCount ? Math.max(...Array.from(P.relief.subarray(0, Math.min(this.activeCount, 3840)))) : 0,
      leaderLineMode: this._leaderMode || 'none',
      tacticalCardVisible: !!this._tcVisible,
      frameCount: this._frameCount,
      lastFrameMs: Number(this._lastFrameMs.toFixed(2))
    };
  }
}

/* ================= 矩形防碰撞工具 ================= */
function rectsOverlap(a, b, pad) {
  const p = pad || 0;
  return !(a.x + a.w + p <= b.x || b.x + b.w + p <= a.x || a.y + a.h + p <= b.y || b.y + b.h + p <= a.y);
}
function clampRect(r, W, minY, maxY) {
  r.x = clamp(r.x, 10, Math.max(10, W - r.w - 10));
  r.y = clamp(r.y, minY, Math.max(minY, maxY - r.h));
  return r;
}
function pushRectOutOf(r, obs, pad) {
  if (!obs || obs.w <= 0 || obs.h <= 0) return;
  if (!rectsOverlap(r, obs, pad)) return;
  const pushUp = (r.y + r.h) - (obs.y - pad);
  const pushDown = (obs.y + obs.h + pad) - r.y;
  const pushLeft = (r.x + r.w) - (obs.x - pad);
  const pushRight = (obs.x + obs.w + pad) - r.x;
  const m = Math.min(pushUp, pushDown, pushLeft, pushRight);
  if (m === pushUp) r.y = obs.y - pad - r.h;
  else if (m === pushDown) r.y = obs.y + obs.h + pad;
  else if (m === pushLeft) r.x = obs.x - pad - r.w;
  else r.x = obs.x + obs.w + pad;
}
