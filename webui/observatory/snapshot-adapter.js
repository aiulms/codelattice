/**
 * snapshot-adapter.js — CodeLattice 真实业务数据适配器（纯函数、零 DOM 依赖）
 *
 * 铁律：
 * 1. 所有节点、边、数字、文件:行号 100% 来自真实 webui.snapshot.v1（以及真实 detect-changes JSON）。
 * 2. 绝不编造符号、调用边、diff 前后代码或风险结论；无数据时如实展示 0 / 空态 / 截断提示。
 * 3. 环境结构星尘（isAmbient）只用于小仓库下烘托黑洞圆环轮廓，alpha 0.18、不可点击、不挂任何符号名。
 */

export const MAX_STARS = 4000;
export const CONTEXT_SLOTS = 160; // 动态上下文星槽：覆盖焦点(1) + 1-hop(48) + 2-hop(36) 及补充邻居（合计 85 <= 160，互不挤占）
export const MAX_CHORDS = 48;
export const MAX_AMBIENT_CHORDS = 240;
export const MAX_HOP2_CHORDS = 36;
export const MAX_HUB_RELIEF = 28;
export const R_MAJOR = 152;
export const R_MINOR = 40;
export const LOW_CONF_THRESHOLD = 0.8;

export const SECTOR_PALETTE = [
  { c0: '#ff5a24', c1: '#ffa726' },
  { c0: '#ec38ff', c1: '#9d4edd' },
  { c0: '#00e5ff', c1: '#38bdf8' },
  { c0: '#2dd4bf', c1: '#10b981' },
  { c0: '#22c55e', c1: '#a3e635' },
  { c0: '#eab308', c1: '#fb7185' },
  { c0: '#60a5fa', c1: '#818cf8' }
];

const TAU = Math.PI * 2;
const BAD_REASON_KEYWORDS = [
  'heuristic', 'ambiguous', 'blind', 'dynamic', 'unresolved',
  'fallback', 'candidate', 'unknown'
];

const RELATION_KINDS = new Set(['calls', 'bridges', 'imports', 'related']);
const STRUCTURAL_KINDS = new Set(['calls', 'bridges', 'imports', 'related', 'defines', 'owns']);

export const clamp = (v, a, b) => (v < a ? a : v > b ? b : v);
export const lerp = (a, b, t) => a + (b - a) * t;

export function wrapAngle(a) {
  while (a > Math.PI) a -= TAU;
  while (a < -Math.PI) a += TAU;
  return a;
}

export function hashStr(s) {
  let h = 2166136261 >>> 0;
  const str = String(s || '');
  for (let i = 0; i < str.length; i++) {
    h ^= str.charCodeAt(i);
    h = Math.imul(h, 16777619);
  }
  return h >>> 0;
}

export function mulberry32(seed) {
  let a = seed >>> 0;
  return function () {
    a |= 0; a = (a + 0x6D2B79F5) | 0;
    let t = Math.imul(a ^ (a >>> 15), 1 | a);
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t;
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export function hexToRgb(hex) {
  const n = parseInt(String(hex).slice(1), 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
}

export function mixRgb(a, b, t) {
  return [
    Math.round(lerp(a[0], b[0], t)),
    Math.round(lerp(a[1], b[1], t)),
    Math.round(lerp(a[2], b[2], t))
  ];
}

export function escapeHtml(s) {
  return String(s == null ? '' : s)
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;')
    .replace(/"/g, '&quot;')
    .replace(/'/g, '&#39;');
}

export function codeHtml(s) {
  return escapeHtml(s).replace(/::/g, '::<wbr>');
}

export function basename(p) {
  const s = String(p || '');
  const i = s.lastIndexOf('/');
  return i >= 0 ? s.slice(i + 1) : s;
}

export function shortFileWithLine(file, line) {
  if (!file) return '';
  const base = basename(file);
  return line ? `${base}:${line}` : base;
}

function fileExtLang(file) {
  const f = String(file || '').toLowerCase();
  if (/\.(rs)$/.test(f)) return 'rust';
  if (/\.(cj)$/.test(f)) return 'cangjie';
  if (/\.(ts|tsx)$/.test(f)) return 'typescript';
  if (/\.(js|jsx|mjs|cjs)$/.test(f)) return 'javascript';
  if (/\.(ets)$/.test(f)) return 'arkts';
  if (/\.(py)$/.test(f)) return 'python';
  if (/\.(sh|bash|zsh)$/.test(f)) return 'shell';
  if (/\.(mm)$/.test(f)) return 'objc';
  if (/\.(m)$/.test(f)) return 'objc';
  if (/\.(cpp|cc|cxx|hpp|hh|hxx)$/.test(f)) return 'cpp';
  if (/\.(c|h)$/.test(f)) return 'c';
  return '';
}

/** 稳定核对键：[source, target, kind] 序列化，避免边重排后远端边 itemKey 变化导致重复核对 */
export function stableCheckKey(source, target, kind) {
  return JSON.stringify([String(source == null ? '' : source), String(target == null ? '' : target), String(kind || 'calls')]);
}

/** 测试文件判定：按真实路径段与文件名模式匹配（test / spec / fixture） */
export function isTestPath(file) {
  const f = String(file || '').replace(/\\/g, '/');
  if (!f) return false;
  if (/(^|\/)(tests?|__tests__|specs?|fixtures?)(\/|$)/i.test(f)) return true;
  if (/(_test|\.test|\.spec)\.[a-z0-9]+$/i.test(f)) return true;
  return false;
}

/** FFI / 跨语言边界判定：@C 声明、ffi 路径、C/C++/ObjC 头文件与实现文件 */
export function isFfiNode(file, name, symKind) {
  const f = String(file || '').replace(/\\/g, '/');
  const n = String(name || '');
  if (/@C\b|@C\s*\(|foreign\s+func|extern\s+"C"/i.test(n)) return true;
  if (/(^|\/)ffi(\/|_|$)|_ffi\.|ffi_/i.test(f) || /(^|::)ffi::/i.test(n)) return true;
  if (/\.(h|hpp|hh|hxx|c|cc|cpp|cxx|m|mm)$/i.test(f)) return true;
  if (symKind === 'foreign' || symKind === 'extern') return true;
  return false;
}

/**
 * 把真实 reason 编码翻译为一句通顺中文；原始编码始终保留在 item.rawReason（由 UI 放进 title 悬浮提示）。
 */
export function translateReason(reason, confidence, edgeKind) {
  const r = String(reason || '').trim();
  const low = r.toLowerCase();
  const confText = typeof confidence === 'number' && Number.isFinite(confidence)
    ? `置信度 ${Math.round(confidence * 100)}%`
    : '';

  if (low === 'call-same-module-resolved') return '同模块直接调用（高置信）';
  if (low === 'call-cross-module-resolved' || low === 'call-imported-resolved') return '跨模块导入调用（已解析）';
  if (low === 'call-receiver-type-method-resolved') return '按显式接收类型解析的方法调用';
  if (low === 'call-stdlib-trait-method-resolved') return '标准库 Trait 方法匹配（启发式）';
  if (low.includes('heuristic') || low.includes('blind')) return '按方法名启发式匹配，建议人工复核';
  if (low.includes('ambiguous')) return '存在多个同名候选目标，需人工确认';
  if (low.includes('unresolved')) return '静态分析未锁定目标，请查看源码';
  if (low === 'call-external-crate-path-resolved') return '外部 Crate 路径直接解析调用';
  if (low === 'call-crate-path-resolved') return '本 Crate 绝对路径直接调用';
  if (low === 'call-associated-fn-resolved') return '关联函数路径解析（需核对归属类型）';
  if (low === 'call-known-enum-constructor') return '已知枚举构造器直接调用';
  if (low === 'cangjie-foreign-to-native-unique-def') return '仓颉 foreign 跨语言 FFI 桥接（唯一原生实现）';
  if (low === 'go-cgo-to-native-unique-def') return 'Go CGO 跨语言调用桥（唯一 C 实现）';
  if (low === 'napi-module-import-and-registration') return 'NAPI 模块导入 ↔ C++ 显式注册桥接';
  if (low === 'napi-declare-to-unique-registration') return 'NAPI 声明 ↔ C++ 唯一注册桥接';
  if (edgeKind === 'bridges') return confText ? `跨语言显式调用桥（${confText}）` : '跨语言显式调用桥（静态证据）';
  if (low === 'function-param-type-access') return '函数参数类型引用（类型关联，非直接调用）';
  if (low === 'function-return-type-access') return '函数返回值类型引用（类型关联，非直接调用）';
  if (low === 'impl-block-target-designation') return 'impl 实现块指向目标类型（结构归属）';

  if (edgeKind === 'imports' || low.includes('import')) {
    return confText ? `导入依赖（${confText}）` : '模块导入依赖';
  }
  if (edgeKind === 'defines') return '文件定义包含该符号（结构归属）';
  if (edgeKind === 'owns') return '工程 / 模块归属关系（结构边）';
  if (edgeKind === 'related') {
    if (low.includes('type')) return confText ? `类型引用关联（${confText}）` : '类型引用关联';
    return confText ? `关联依赖（${confText}）` : '关联依赖（非直接调用边）';
  }
  if (r) {
    // 未收录的 reason 保留可读编码片段，避免误导为已确认调用
    const clean = r.replace(/^call-/, '').replace(/-/g, ' ');
    return confText ? `${clean}（${confText}）` : clean;
  }
  return edgeKind === 'calls'
    ? (confText ? `调用边（${confText}）` : '调用边')
    : `关联依赖（${edgeKind || 'related'}）`;
}

function hasBadReasonKeyword(reason) {
  const low = String(reason || '').toLowerCase();
  return BAD_REASON_KEYWORDS.some(k => low.includes(k));
}

/**
 * 将一条真实 graph 边归入 3 类视觉语义之一（confirmed / candidate / boundary）：
 * 判定优先级说明（保证诚实，不夸大置信度）：
 * - 测试 / FFI / risk 节点边界优先标为 boundary（若伴随真实风险告警再以红色呈现）；
 * - 非测试边界中，置信度 < 0.80 或 reason 含启发式/歧义/未解析关键词的一律标为 candidate（琥珀虚线待核对），
 *   即使它恰好跨模块，也优先提醒人工核对，而不是混进普通跨模块绿青光束；
 * - 其余跨模块、跨语言、imports 或非 calls 类型关联边标为 boundary（青色实线）；
 * - 只有 kind === calls 且置信度 >= 0.80（或未给置信度）且 reason 干净才是 confirmed（纯白实线）。
 */
export function classifyRelation(focal, other, edge, ctxInfo) {
  const confidence = typeof edge.confidence === 'number' && Number.isFinite(edge.confidence)
    ? edge.confidence : null;
  const reasonLow = String(edge.reason || '').toLowerCase();
  const crossModule = !!(other.moduleKey && focal.moduleKey && other.moduleKey !== focal.moduleKey);
  const isBridge = edge.kind === 'bridges';
  const crossLang = !!(
    isBridge ||
    (other.language && focal.language && other.language !== focal.language) ||
    other.isExternal || focal.isExternal
  );
  const isTest = !!other.isTest;
  const isFfi = !!(isBridge || other.isFfi || focal.isFfi || /(@c\b|ffi[-_:]|\bextern\s*"|foreign\s+func)/i.test(edge.reason || ''));
  const isRisk = other.kind === 'risk' || focal.kind === 'risk';
  const candidateHit = (confidence != null && confidence < LOW_CONF_THRESHOLD) || hasBadReasonKeyword(edge.reason);
  const cleanHighCall = edge.kind === 'calls'
    && (confidence == null || confidence >= LOW_CONF_THRESHOLD)
    && !hasBadReasonKeyword(edge.reason);

  let category;
  if (isRisk || isTest || isFfi) {
    category = 'boundary';
  } else if (candidateHit) {
    category = 'candidate';
  } else if (crossModule || crossLang || edge.kind === 'imports' || edge.kind !== 'calls') {
    category = 'boundary';
  } else if (cleanHighCall) {
    category = 'confirmed';
  } else {
    category = 'candidate'; // 兜底保守：无法证明为高置信直接调用时不冒充纯白实线
  }

  // 告警红只在真实风险信号存在时启用（detect-changes 高/严重风险或真实 risk 节点）
  const dcHighRisk = !!(ctxInfo && (ctxInfo.risk === 'high' || ctxInfo.risk === 'critical'));
  const alert = other.kind === 'risk' || dcHighRisk;

  return { category, confidence, crossModule, crossLang, isTest, isFfi, isRisk, alert };
}

function cleanGraphLabel(label, id, kind, file) {
  let s = String(label || '').trim();
  if (!s) return kind === 'risk' ? `风险节点 · ${basename(file) || '未知'}` : id;
  if (kind === 'risk' && s.startsWith('diag:')) {
    return `风险诊断 · ${basename(file) || s.split('::')[1] || '路径'}`;
  }
  if (s.startsWith('symbol:')) s = s.slice(7);
  // 清洗 Python/工作区原始内部符号 ID（如 `mtkclient::py:sym:Tools/brom_to_offs.py:main:56` -> `main`）
  const pyMatch = s.match(/(?:^|::)[a-z]+:sym:[^:]+:([^:]+)(?::\d+)?$/);
  if (pyMatch && pyMatch[1]) return pyMatch[1];
  return s;
}

/**
 * 根据节点真实信息推导细粒度模块桶 key（moduleKey）与候选短标签：
 * 1. 无本地文件的标准库/外部符号（file 为空或 '?'）→ '@external'（外部与标准库）；
 * 2. 优先按真实文件路径目录段（crates/<pkg>、packages/<pkg>、apps/<pkg>、src/<sub>、tests、examples 等）；
 * 3. moduleGraph.modules 前缀匹配 或 有效 modulePath 顶级段；
 * 4. 多语言工作区退化为 language。
 */
function deriveRawBucket(n, ctx) {
  if (!n.file || n.file === '?') {
    return { key: '@external', label: '外部与标准库' };
  }
  const cleanPath = n.file.replace(/\\/g, '/').replace(/^\.\//, '');
  const segs = cleanPath.split('/').filter(s => s && s !== '.');
  const isExternalByModule = n.isExternal;

  if (segs.length >= 2) {
    const top = segs[0];
    const second = segs[1];
    if (top === 'crates' || top === 'packages' || top === 'apps' || top === 'modules' || top === 'libs') {
      return { key: `${top}/${second}`, label: second };
    }
    if (top === 'tests' || top === 'test' || top === 'spec' || top === 'specs' || top === '__tests__') {
      return { key: 'tests', label: 'tests' };
    }
    if (top === 'examples' || top === 'fixtures') {
      return { key: top, label: top };
    }
    if (top === 'src' || top === 'lib' || top === 'include') {
      if (segs.length >= 3) return { key: `${top}/${second}`, label: second };
      // 文件直接位于 src/ 下：优先用 modulePath（去掉 crate/self/src 容器前缀）给出真实语义模块
      if (n.modulePath && n.modulePath !== 'crate' && n.modulePath !== 'src' && n.modulePath !== '(unknown)') {
        let mp = n.modulePath.split('::').filter(x => x && x !== 'crate' && x !== 'self');
        if (mp.length >= 2 && (mp[0] === 'src' || mp[0] === 'lib' || mp[0] === 'include')) mp = mp.slice(1);
        if (mp.length >= 1 && mp[0] !== n.name && mp[0] !== top) {
          return { key: `${top}/${mp[0]}`, label: mp[0] };
        }
      }
      // 其次按 moduleGraph 真实模块 id 做文件名前缀匹配（如 composable_ui_window.cj -> composable_ui）
      const stem = basename(cleanPath).replace(/\.[^.]+$/, '');
      const modIds = (ctx.modules || []).map(m => String(m.id || ''))
        .filter(id => id && id.length >= 3 && id !== '(unknown)' && id !== top)
        .sort((a, b) => b.length - a.length);
      for (const mid of modIds) {
        if (stem === mid || stem.startsWith(mid + '_')) {
          return { key: `${top}/${mid}`, label: mid };
        }
      }
      return { key: top, label: top };
    }
    return { key: top, label: top };
  }

  // 根目录文件（如 main.py、a.rs）或未命名空间路径
  if (isExternalByModule) return { key: '@external', label: '外部与标准库' };
  for (const m of ctx.modules) {
    const mid = String(m.id || '');
    if (mid && mid !== '(unknown)' && (cleanPath === mid || cleanPath.startsWith(mid + '/'))) {
      return { key: mid, label: mid.split('/').pop() };
    }
  }
  if (n.modulePath && n.modulePath !== 'crate' && n.modulePath !== '(unknown)') {
    const seg = n.modulePath.split('::').filter(Boolean)[0];
    if (seg) return { key: seg, label: seg };
  }
  if (ctx.multiLang && n.language) {
    return { key: 'lang:' + n.language, label: n.language };
  }
  return { key: '@root', label: '根目录文件' };
}

/** 超长模块标签优雅缩短（> maxLen 字符）：优先去 _test / 冗余通用前缀，再去中间冗余 token，最后才中略 */
export function compactLongLabel(label, maxLen = 20) {
  const limit = Math.max(8, maxLen || 20);
  const orig = String(label || '').trim();
  if (orig.length <= limit) return orig;
  const sep = orig.includes('/') && !orig.includes('_') ? '/' : '_';
  const genericHead = new Set(['shared', 'common', 'base', 'core', 'lib', 'internal', 'pkg']);

  let s = orig.replace(/(_test|_spec|-test|-spec)$/i, '');
  if (s.length < 4) s = orig;

  let tokens = s.split(/[_/]/).filter(Boolean);
  while (tokens.length > 2 && genericHead.has(tokens[0].toLowerCase())) {
    const cand = tokens.slice(1).join(sep);
    if (cand.length < 4) break;
    tokens = tokens.slice(1);
    if (tokens.join(sep).length <= limit) break;
  }
  s = tokens.join(sep);
  if (s.length <= limit) return s;

  // >= 3 个 token 时，从中间向外丢弃次要修饰词，保留首尾核心语义 token
  if (tokens.length >= 3) {
    const kept = tokens.slice();
    while (kept.length > 2 && kept.join(sep).length > limit) {
      const mid = Math.floor((kept.length - 1) / 2);
      const removeIdx = mid === 0 ? 1 : (mid === kept.length - 1 ? kept.length - 2 : mid);
      kept.splice(removeIdx, 1);
    }
    s = kept.join(sep);
    if (s.length <= limit) return s;
  }

  // 最后兜底：保留首尾的中略（严格不超过 limit，且带完整可读首尾）
  const head = Math.max(3, Math.ceil((limit - 1) * 0.55));
  const tail = Math.max(2, limit - 1 - head);
  return s.slice(0, head) + '…' + s.slice(-tail);
}

/**
 * 计算一组扇区在 3D 星环上的干净路牌短标签：
 * - 当 >= 3 个未分配扇区共享下划线/斜杠 token 前缀（如 shared_operation_），自动剥除该公共前缀；
 * - 剥除后每根茎干必须 >= 2 字符且互不重复，避免把 calls / calls_index 削成空串；
 * - 多轮聚类最多 3 轮（支持主前缀剥除后再处理次级前缀），所有完整标签仍保留在 sec.label / fullLabel。
 */
export function computeSectorShortLabels(labels) {
  const list = (labels || []).map(l => String(l || ''));
  const n = list.length;
  const assigned = new Array(n).fill(null);
  const tokenized = list.map(s => {
    const sep = s.includes('/') && !s.includes('_') ? '/' : '_';
    return { sep, tokens: s.split(/[_/]/).filter(Boolean) };
  });

  for (let round = 0; round < 3; round++) {
    const clusters = new Map();
    for (let i = 0; i < n; i++) {
      if (assigned[i] != null) continue;
      const { sep, tokens } = tokenized[i];
      for (let k = 1; k < tokens.length; k++) {
        const pTokens = tokens.slice(0, k);
        // 前缀段本身不能只是无意义单字/极短噪声（至少 2 字符）
        const pStr = pTokens.join(sep);
        if (pStr.length < 2) continue;
        const mapKey = sep + '::' + pStr;
        let c = clusters.get(mapKey);
        if (!c) {
          c = { sep, pStr, members: [] };
          clusters.set(mapKey, c);
        }
        c.members.push(i);
      }
    }

    let best = null;
    for (const c of clusters.values()) {
      if (c.members.length < 3) continue;
      const stems = new Set();
      let ok = true;
      for (const idx of c.members) {
        const stem = tokenized[idx].tokens.slice(c.pStr.split(c.sep).length).join(c.sep);
        const sk = stem.toLowerCase();
        if (stem.length < 2 || stems.has(sk)) { ok = false; break; }
        stems.add(sk);
      }
      if (!ok) continue;
      const saved = c.pStr.length * c.members.length;
      if (!best || saved > best.saved || (saved === best.saved && c.members.length > best.members.length) || (saved === best.saved && c.members.length === best.members.length && c.pStr.length > best.pStr.length)) {
        best = { sep: c.sep, pStr: c.pStr, pLen: c.pStr.split(c.sep).length, members: c.members, saved };
      }
    }

    if (!best) break;
    for (const idx of best.members) {
      const stem = tokenized[idx].tokens.slice(best.pLen).join(best.sep);
      assigned[idx] = compactLongLabel(stem, 20);
    }
  }

  const out = list.map((lbl, i) => assigned[i] != null ? assigned[i] : compactLongLabel(lbl, 20));
  // 全局去重：若短标签碰撞，回退用完整标签压缩版本；仍冲突则追加短序号
  const seen = new Map();
  for (let i = 0; i < out.length; i++) {
    let cand = out[i] || '模块';
    const key = cand.toLowerCase();
    if (seen.has(key)) {
      cand = compactLongLabel(list[i], 20);
      let k = 2;
      let candKey = cand.toLowerCase();
      while (seen.has(candKey)) {
        cand = `${cand.slice(0, 16)}_${k++}`;
        candKey = cand.toLowerCase();
      }
    }
    seen.set(cand.toLowerCase(), true);
    out[i] = cand;
  }
  return out;
}

/** 构建 2~7 个动态彩色扇区，输出 0..TAU 的 uStart/uEnd 弧段 */
function buildSectors(buckets) {
  const total = buckets.reduce((s, b) => s + b.count, 0) || 1;
  const n = buckets.length;
  const gap = n > 1 ? 0.034 : 0;
  const avail = TAU - gap * n;
  // 小扇区最小权重保护：避免 2 个文件的测试模块在星环上细到看不见（纯角度排布，不改任何计数）
  const weights = buckets.map(b => Math.max(b.count, total * (n <= 7 ? 0.055 : 0.05)));
  const wSum = weights.reduce((a, b) => a + b, 0) || 1;

  let cursor = -Math.PI * 0.5;
  const secs = buckets.map((b, i) => {
    const span = (weights[i] / wSum) * avail;
    const pal = SECTOR_PALETTE[b.colorIdx != null ? b.colorIdx : i % SECTOR_PALETTE.length];
    const sec = {
      index: i,
      id: b.key,
      key: b.key,
      label: b.label,
      short: b.label,
      shortLabel: b.label,
      fullLabel: b.label,
      count: b.count,
      fullSymbols: b.fullSymbols != null ? b.fullSymbols : b.count,
      fullFiles: b.fullFiles != null ? b.fullFiles : 0,
      isOther: !!b.isOther,
      pinned: !!b.pinned,
      hiddenModules: Array.isArray(b.hiddenModules) ? b.hiddenModules : [],
      c0: pal.c0,
      c1: pal.c1,
      rgb0: hexToRgb(pal.c0),
      rgb1: hexToRgb(pal.c1),
      uStart: cursor,
      uEnd: cursor + span
    };
    cursor += span + gap;
    return sec;
  });
  const shorts = computeSectorShortLabels(secs.map(s => s.label));
  secs.forEach((sec, i) => { sec.shortLabel = shorts[i]; sec.short = shorts[i]; });
  return secs;
}

/**
 * 按指定排序模式（'dep' 被依赖优先 / 'size' 全量符号体量）与置顶模块构建星环扇区与全量模块清单。
 * 保持节点原始归属 origBucketKey 不被破坏，允许用户随时无损重排或展开「其他 N 个模块」。
 */
function computeSectorLayout(baseBuckets, nodesById, ctx, moduleDepById, opts = {}) {
  const sortMode = opts.sortMode === 'size' ? 'size' : 'dep';
  const pinnedList = Array.isArray(opts.pinnedKeys) ? opts.pinnedKeys.filter(Boolean) : [];
  const pinnedSet = new Set(pinnedList);

  const starBuckets = baseBuckets.filter(b => b.hasSampledStars);
  const moreThanSeven = starBuckets.length > 7;

  const compareBuckets = (a, b) => {
    const ap = pinnedSet.has(a.key) ? 0 : 1;
    const bp = pinnedSet.has(b.key) ? 0 : 1;
    if (ap !== bp) return ap - bp;
    // 多模块仓库下，本地真实模块优先于「外部与标准库」进入前 6 彩色扇区
    if (moreThanSeven && a.isExternal !== b.isExternal) return a.isExternal ? 1 : -1;
    if (sortMode === 'size') {
      return (b.fullSymbols - a.fullSymbols)
        || (b.count - a.count)
        || (b.transitiveDependents - a.transitiveDependents)
        || (b.directDependents - a.directDependents)
        || a.key.localeCompare(b.key);
    }
    // 默认 'dep'：传递被依赖数优先 -> 直接被依赖数 -> 全量真实符号数 -> 抽样节点数
    return (b.transitiveDependents - a.transitiveDependents)
      || (b.directDependents - a.directDependents)
      || (b.fullSymbols - a.fullSymbols)
      || (b.count - a.count)
      || a.key.localeCompare(b.key);
  };

  const rankedStar = starBuckets.slice().sort(compareBuckets);
  const rankedAll = baseBuckets.slice().sort(compareBuckets);

  let sectors;
  let otherBucket = null;
  const topKeys = new Set();

  if (rankedStar.length > 7) {
    const top6 = rankedStar.slice(0, 6).map((b, i) => {
      topKeys.add(b.key);
      return { ...b, colorIdx: i, pinned: pinnedSet.has(b.key) };
    });
    const tail = rankedStar.slice(6);
    const tailKeys = new Set(tail.map(b => b.key));
    const otherCount = tail.reduce((acc, b) => acc + b.count, 0);
    const otherFullSyms = tail.reduce((acc, b) => acc + b.fullSymbols, 0);
    const otherFullFiles = tail.reduce((acc, b) => acc + b.fullFiles, 0);
    // 合并未抽入星环的极小兄弟项目到折叠清单中（总数诚实反映全部非前 6 模块）
    const extraHidden = rankedAll.filter(b => !b.hasSampledStars && !topKeys.has(b.key));
    const hiddenAll = [...tail, ...extraHidden];
    otherBucket = {
      key: '__other_modules__',
      label: hiddenAll.length > 1 ? `其他 ${hiddenAll.length} 个模块` : '其他模块',
      count: Math.max(1, otherCount),
      fullSymbols: otherFullSyms + extraHidden.reduce((acc, b) => acc + b.fullSymbols, 0),
      fullFiles: otherFullFiles + extraHidden.reduce((acc, b) => acc + b.fullFiles, 0),
      colorIdx: 6,
      isOther: true,
      hiddenModules: hiddenAll.map(b => ({
        key: b.key, label: b.label, count: b.count,
        fullSymbols: b.fullSymbols, fullFiles: b.fullFiles,
        directDependents: b.directDependents, transitiveDependents: b.transitiveDependents,
        depWeight: b.depWeight, languages: b.languages, hasSampledStars: b.hasSampledStars
      }))
    };
    sectors = buildSectors([...top6, otherBucket]);
    for (const n of nodesById.values()) {
      const ok = n.origBucketKey || n.bucketKey;
      n.bucketKey = tailKeys.has(ok) ? otherBucket.key : ok;
    }
  } else {
    const kept = rankedStar.map((b, i) => {
      topKeys.add(b.key);
      return { ...b, colorIdx: i, pinned: pinnedSet.has(b.key) };
    });
    sectors = buildSectors(kept);
    for (const n of nodesById.values()) {
      const ok = n.origBucketKey || n.bucketKey;
      n.bucketKey = ok;
    }
  }

  const sectorIndexByKey = new Map(sectors.map(s => [s.key, s.index]));
  const defaultSector = sectors.length ? sectors[0].index : 0;
  for (const n of nodesById.values()) {
    let bi = sectorIndexByKey.get(n.bucketKey);
    if (bi == null) {
      const ok = n.origBucketKey || deriveRawBucket(n, ctx).key;
      bi = sectorIndexByKey.get(ok);
      if (bi == null && otherBucket) bi = sectorIndexByKey.get(otherBucket.key);
    }
    n.sectorIndex = bi != null ? bi : defaultSector;
    n.sectorId = sectors[n.sectorIndex] ? sectors[n.sectorIndex].id : '';
    n.sectorLabel = sectors[n.sectorIndex] ? sectors[n.sectorIndex].label : '';
  }

  // 扇区级反向依赖聚合（仅对非「其他模块」聚合或如实取该扇区最大值）
  const secDepAgg = new Map();
  for (const n of nodesById.values()) {
    if (n.sectorIndex == null || !(n.depWeight > 0)) continue;
    const cur = secDepAgg.get(n.sectorIndex) || { w: 0, direct: 0, trans: 0 };
    cur.w = Math.max(cur.w, n.depWeight || 0);
    cur.direct = Math.max(cur.direct, n.directDependents || 0);
    cur.trans = Math.max(cur.trans, n.transitiveDependents || 0);
    secDepAgg.set(n.sectorIndex, cur);
  }
  for (const sec of sectors) {
    if (sec.isOther) {
      // 折叠桶不冒充单一高依赖底座，避免视觉误导
      sec.depWeight = 0;
      sec.directDependents = 0;
      sec.transitiveDependents = 0;
      continue;
    }
    const tailKey = sec.key.includes('/') ? sec.key.split('/').pop() : sec.key;
    const directMod = moduleDepById.get(sec.key) || moduleDepById.get(tailKey);
    const agg = secDepAgg.get(sec.index);
    sec.depWeight = clamp(Math.max(agg ? agg.w : 0, directMod ? directMod.weight : 0), 0, 1);
    sec.directDependents = Math.max(agg ? agg.direct : 0, directMod ? directMod.direct : 0);
    sec.transitiveDependents = Math.max(agg ? agg.trans : 0, directMod ? directMod.trans : 0);
  }

  // 预选每个原始模块的最佳代表真实符号（供模块清单与搜索直达模块使用）
  const topNodeByBucket = new Map();
  for (const n of nodesById.values()) {
    if (n.kind === 'package') continue;
    const ok = n.origBucketKey || n.bucketKey;
    if (!ok) continue;
    const score = (n.kind === 'symbol' ? 100000 : 0)
      + (n.isHotspot || n.hotspotRank >= 0 ? 50000 : 0)
      + (n.entryPoint ? 20000 : 0)
      + (n.inDegree + n.outDegree) * 10
      + (n.inGraph ? 5 : 0);
    const prev = topNodeByBucket.get(ok);
    if (!prev || score > prev.score) topNodeByBucket.set(ok, { id: n.id, score });
  }

  const allModules = rankedAll.map((b, rank) => {
    const inTopRing = topKeys.has(b.key);
    const secIdx = inTopRing ? (sectorIndexByKey.get(b.key) ?? defaultSector) : (otherBucket ? sectorIndexByKey.get(otherBucket.key) : defaultSector);
    const sec = sectors[secIdx];
    const topRec = topNodeByBucket.get(b.key);
    return {
      rank: rank + 1,
      key: b.key,
      label: b.label,
      shortLabel: (inTopRing && sec) ? sec.shortLabel : compactLongLabel(b.label, 24),
      count: b.count,
      fullSymbols: b.fullSymbols,
      fullFiles: b.fullFiles,
      directDependents: b.directDependents,
      transitiveDependents: b.transitiveDependents,
      depWeight: b.depWeight,
      languages: b.languages,
      isExternal: b.isExternal,
      hasSampledStars: b.hasSampledStars,
      inTopRing,
      pinned: pinnedSet.has(b.key),
      sectorIndex: secIdx,
      color: inTopRing && sec ? sec.c0 : '#64748b',
      topNodeId: topRec ? topRec.id : null
    };
  });

  return { sectors, allModules };
}

/**
 * 动态重排已有快照模型的星环扇区（切换「按被依赖 / 按体量」或置顶某个原本折叠在「其他」里的模块）。
 */
export function rebuildSectorsForModel(model, opts = {}) {
  if (!model || !Array.isArray(model._baseBuckets)) return null;
  const sortMode = opts.sortMode === 'size' ? 'size' : (opts.sortMode === 'dep' ? 'dep' : (model.sectorSortMode || 'dep'));
  const pinnedKeys = Array.isArray(opts.pinnedKeys) ? opts.pinnedKeys.slice(0, 3) : (model.pinnedModuleKeys || []);
  const res = computeSectorLayout(model._baseBuckets, model.nodesById, model._bucketCtx || { modules: [], multiLang: false }, model._moduleDepById || new Map(), {
    sortMode,
    pinnedKeys
  });
  model.sectors = res.sectors;
  model.allModules = res.allModules;
  model.sectorSortMode = sortMode;
  model.pinnedModuleKeys = pinnedKeys;
  model.ambientChords = buildAmbientChords({ sectors: model.sectors, nodesById: model.nodesById, edges: model.edges });
  // 同步搜索目录中的 sectorIndex
  const defaultSector = model.sectors.length ? model.sectors[0].index : 0;
  for (const item of (model.searchCatalog || [])) {
    const n = model.nodesById.get(item.id);
    if (n) item.sectorIndex = n.sectorIndex;
    else if (item.type === 'file' && item.file) {
      const idx = model.sectors.findIndex(s => !s.isOther && item.file.startsWith(s.key));
      item.sectorIndex = idx >= 0 ? idx : defaultSector;
    }
  }
  return res;
}

/**
 * 将真实 webui.snapshot.v1 JSON 适配为观测舱模型。
 * @param {object} rawSnapshot 原始 webui.snapshot.v1 JSON
 * @param {object} metaOverride 来自列表接口或本地的补充元信息（id / rootLabel / createdAt 等）
 */
export function buildSnapshotModel(rawSnapshot, metaOverride = {}) {
  if (!rawSnapshot || typeof rawSnapshot !== 'object') {
    throw new Error('快照文件内容不是有效的 JSON 对象');
  }
  const graph = rawSnapshot.graph || {};
  const graphNodes = Array.isArray(graph.nodes) ? graph.nodes : [];
  const graphEdges = Array.isArray(graph.edges) ? graph.edges : [];
  const explore = rawSnapshot.explore || {};
  const exploreSymbols = Array.isArray(explore.symbols) ? explore.symbols : [];
  const moduleGraph = rawSnapshot.moduleGraph || {};
  const modules = Array.isArray(moduleGraph.modules) ? moduleGraph.modules : [];
  const insights = rawSnapshot.insights || {};

  if (!graphNodes.length && !exploreSymbols.length && !Array.isArray(rawSnapshot.graph?.edges)) {
    throw new Error('该 JSON 不是有效的 webui.snapshot.v1 快照（缺少 graph / explore 字段）');
  }

  const metaRaw = rawSnapshot._meta && typeof rawSnapshot._meta === 'object' ? rawSnapshot._meta : {};
  const root = metaOverride.root || metaRaw.root || rawSnapshot.root || '';
  const fallbackLabel = root && !root.startsWith('<') ? basename(root.replace(/\/+$/, '')) : '';
  const summaryRaw = rawSnapshot.summary || {};
  const langRaw = metaOverride.language || metaRaw.language || rawSnapshot.language || summaryRaw.language || '';
  const languages = Array.isArray(rawSnapshot.languages) && rawSnapshot.languages.length
    ? rawSnapshot.languages.slice()
    : (Array.isArray(summaryRaw.languages) && summaryRaw.languages.length ? summaryRaw.languages.slice() : (langRaw && langRaw !== 'auto' ? [langRaw] : []));
  const multiLang = languages.length > 1;

  const meta = {
    id: metaOverride.id || metaRaw.id || '',
    root,
    rootLabel: metaOverride.rootLabel || metaRaw.rootLabel || rawSnapshot.rootLabel || fallbackLabel || '本地快照',
    language: langRaw || languages[0] || 'auto',
    languages,
    isWorkspace: !!(metaOverride.workspaceMode ?? metaRaw.workspaceMode ?? rawSnapshot.workspaceMode ?? (rawSnapshot.inspectionSummary ? true : (languages.length > 1))),
    createdAt: metaOverride.createdAt || metaRaw.createdAt || rawSnapshot.generatedAt || '',
    generatedAt: rawSnapshot.generatedAt || '',
    toolVersion: summaryRaw.toolVersion || rawSnapshot.generatedFrom?.toolVersion || '',
    schemaVersion: rawSnapshot.schemaVersion || 'webui.snapshot.v1'
  };

  const ctx = { modules, multiLang };
  // B4 模块全量元信息与反向依赖权重索引（id -> { id, symbols, files, languages, weight, direct, trans }）
  const moduleDepById = new Map();
  for (const m of modules) {
    if (!m || m.id == null) continue;
    moduleDepById.set(String(m.id), {
      id: String(m.id),
      symbols: Number(m.symbols) || 0,
      files: Number(m.files) || 0,
      languages: Array.isArray(m.languages) ? m.languages.slice() : [],
      weight: clamp(Number(m.depWeight) || 0, 0, 1),
      direct: Number(m.directDependents) || 0,
      trans: Number(m.transitiveDependents) || 0
    });
  }

  // 1) explore 符号索引（用于补全 kindLabel / endLine / 可见性，以及补充 graph 截断未展开的真实符号）
  const exploreById = new Map();
  const exploreByLabelFile = new Map();
  for (const s of exploreSymbols) {
    if (!s || !s.id) continue;
    exploreById.set(s.id, s);
    const key = `${s.file || ''}::${s.name || ''}`;
    if (!exploreByLabelFile.has(key)) exploreByLabelFile.set(key, s);
  }

  const nodesById = new Map();
  const defaultLang = (!multiLang && langRaw && langRaw !== 'auto') ? langRaw : '';

  function normalizeNode(n, inGraph) {
    const id = String(n.id);
    const kind = inGraph ? (n.kind || 'symbol') : 'symbol';
    const ex = exploreById.get(id) || (!inGraph ? n : null);
    const rawFile = (typeof n.file === 'string' && n.file && n.file !== '?') ? n.file
      : (ex && typeof ex.file === 'string' && ex.file !== '?') ? ex.file : '';
    const line = (typeof n.line === 'number' && n.line > 0) ? n.line
      : (ex && typeof ex.line === 'number' && ex.line > 0) ? ex.line : null;
    const endLine = (ex && typeof ex.endLine === 'number' && ex.endLine > 0) ? ex.endLine
      : (typeof n.lineEnd === 'number' && n.lineEnd > 0 ? n.lineEnd : null);
    const label = n.label || (ex && ex.name) || id;
    const isExternal = (!rawFile) && kind === 'symbol';
    const language = n.language || (ex && ex.language) || fileExtLang(rawFile) || defaultLang || '';
    const shortName = kind === 'file'
      ? basename(label || rawFile)
      : cleanGraphLabel(ex && ex.name ? ex.name : label, id, kind, rawFile);

    const rec = {
      id,
      kind,
      symKind: (ex && ex.kind) || (kind !== 'symbol' ? kind : ''),
      kindLabel: (ex && ex.kindLabel) || ({ symbol: '符号', file: '文件', risk: '风险点', package: '包/工程' }[kind] || kind),
      label: String(label),
      name: String(shortName),
      fullLabel: String(label),
      file: rawFile,
      line,
      endLine,
      modulePath: n.modulePath || '',
      visibility: n.visibility || (ex && ex.visibility) || '',
      exported: ex ? !!ex.exported : false,
      language,
      isExternal,
      isTest: isTestPath(rawFile),
      isFfi: n.ffi === true || isFfiNode(rawFile, shortName, (ex && ex.kind) || ''),
      unresolvedCount: typeof n.unresolvedCount === 'number' ? n.unresolvedCount : 0,
      unresolvedCalls: Array.isArray(n.unresolvedCalls) ? n.unresolvedCalls : [],
      possibleCallerCount: typeof n.possibleCallerCount === 'number' ? n.possibleCallerCount : 0,
      possibleCallerIds: Array.isArray(n.possibleCallerIds) ? n.possibleCallerIds : [],
      inGraph: !!inGraph,
      inDegree: 0,
      outDegree: 0,
      callIn: 0,
      callOut: 0,
      effDegree: 0,
      fanIn: null,
      fanOut: null,
      hotspotRank: -1,
      isHotspot: false,
      entryPoint: false,
      depWeight: 0,
      directDependents: 0,
      transitiveDependents: 0,
      depModuleId: null
    };
    const b = deriveRawBucket(rec, ctx);
    // 所属模块反向依赖权重：优先使用后端写入节点的 depWeight，否则按文件/桶键匹配 moduleGraph 模块 id
    const segs = rawFile ? rawFile.replace(/\\/g, '/').split('/') : [];
    const candModIds = [];
    if (b.key) candModIds.push(b.key, ...b.key.split('/'));
    if (segs[0]) candModIds.push(segs[0]);
    if (segs[1]) candModIds.push(segs[1]);
    for (const cid of candModIds) {
      if (moduleDepById.has(cid)) {
        const md = moduleDepById.get(cid);
        rec.depModuleId = cid;
        rec.depWeight = md.weight;
        rec.directDependents = md.direct;
        rec.transitiveDependents = md.trans;
        break;
      }
    }
    if (typeof n.depWeight === 'number' && Number.isFinite(n.depWeight)) {
      rec.depWeight = clamp(n.depWeight, 0, 1);
      if (typeof n.transitiveDependents === 'number') rec.transitiveDependents = n.transitiveDependents;
    }
    rec.bucketKey = b.key;
    rec.bucketLabel = b.label;
    rec.origBucketKey = b.key;
    rec.origBucketLabel = b.label;
    rec.moduleKey = b.key; // 细粒度语义模块键（用于跨模块边诚实判定）
    return rec;
  }

  for (const n of graphNodes) {
    if (!n || !n.id) continue;
    const id = String(n.id);
    if (nodesById.has(id)) continue;
    nodesById.set(id, normalizeNode(n, true));
  }

  const exploreOnlyCount = { n: 0 };
  for (const s of exploreSymbols) {
    if (!s || !s.id) continue;
    const id = String(s.id);
    if (nodesById.has(id)) continue;
    nodesById.set(id, normalizeNode(s, false));
    exploreOnlyCount.n++;
  }

  // 2) 真实边索引：强制 source / target 都存在于 nodesById（不建悬空边索引）
  const outEdges = new Map();
  const inEdges = new Map();
  const edges = [];
  for (let i = 0; i < graphEdges.length; i++) {
    const e = graphEdges[i];
    if (!e || !e.source || !e.target) continue;
    const s = String(e.source), t = String(e.target);
    if (!nodesById.has(s) || !nodesById.has(t)) continue;
    const norm = {
      edgeIndex: i,
      edgeKey: e.relationKey || `e${i}`,
      source: s,
      target: t,
      kind: e.kind || 'related',
      confidence: typeof e.confidence === 'number' && Number.isFinite(e.confidence) ? e.confidence : null,
      reason: e.reason || '',
      bridgeKind: e.bridgeKind || '',
      sourceLanguage: e.sourceLanguage || '',
      targetLanguage: e.targetLanguage || '',
      externalName: e.externalName || ''
    };
    edges.push(norm);
    if (!outEdges.has(s)) outEdges.set(s, []);
    if (!inEdges.has(t)) inEdges.set(t, []);
    outEdges.get(s).push(norm);
    inEdges.get(t).push(norm);

    const ns = nodesById.get(s), nt = nodesById.get(t);
    ns.outDegree++; nt.inDegree++;
    if (norm.kind === 'calls') { ns.callOut++; nt.callIn++; }
    const sStructural = ns.kind !== 'symbol' && ns.kind !== 'risk';
    const tStructural = nt.kind !== 'symbol' && nt.kind !== 'risk';
    if (RELATION_KINDS.has(norm.kind) || sStructural) ns.effDegree++;
    if (RELATION_KINDS.has(norm.kind) || tStructural) nt.effDegree++;
    if (RELATION_KINDS.has(norm.kind)) { ns.relOut = (ns.relOut || 0) + 1; nt.relIn = (nt.relIn || 0) + 1; }
  }

  // 3) 真实热点与入口（insights.hotspots / entryPoints，辅以真实度中心性兜底排序）
  const hotspots = [];
  const hotspotIds = new Set();
  const rawHotspots = Array.isArray(insights.hotspots) ? insights.hotspots : [];
  rawHotspots.forEach((h, idx) => {
    const hid = h && h.id ? String(h.id) : '';
    const rec = hid ? nodesById.get(hid) : null;
    const target = rec || [...nodesById.values()].find(n => n.label === h?.name && (!h?.file || n.file === h.file));
    if (target && !hotspotIds.has(target.id)) {
      hotspotIds.add(target.id);
      target.isHotspot = true;
      target.hotspotRank = idx;
      if (typeof h.fanIn === 'number') target.fanIn = h.fanIn;
      if (typeof h.fanOut === 'number') target.fanOut = h.fanOut;
      hotspots.push(target);
    }
  });
  // 若快照 hotspots 不足 8 个符号热点，按真实调用度中心性补齐候选（全部来自真实 graph.edges 统计）
  const byCentrality = [...nodesById.values()]
    .filter(n => n.kind === 'symbol' && !hotspotIds.has(n.id) && (n.inDegree + n.outDegree) > 0)
    .sort((a, b) => (b.callIn + b.callOut) - (a.callIn + a.callOut) || b.inDegree - a.inDegree);
  const extraHotspots = [];
  for (const n of byCentrality) {
    if (hotspots.length + extraHotspots.length >= 8) break;
    extraHotspots.push(n);
    hotspotIds.add(n.id);
  }
  const quickHotspots = [
    ...hotspots.filter(n => n.kind === 'symbol'),
    ...extraHotspots,
    ...hotspots.filter(n => n.kind !== 'symbol')
  ].slice(0, 8);

  const entryRaw = Array.isArray(insights.entryPoints) ? insights.entryPoints : [];
  const entryList = [];
  for (const ep of entryRaw) {
    const eid = typeof ep === 'string' ? ep : (ep && ep.id ? String(ep.id) : '');
    const rec = eid ? nodesById.get(eid) : null;
    const target = rec || [...nodesById.values()].find(n => n.name === (ep?.name || ep) || n.label === (ep?.name || ep));
    if (target && !target.entryPoint) {
      target.entryPoint = true;
      entryList.push(target);
    }
  }

  // 4) 动态模块扇区：保留原始模块归属与全量指标，支持按「被依赖优先 / 全量符号体量」无损重排与置顶展开
  const starEligible = [...nodesById.values()].filter(n => n.kind === 'symbol' || n.kind === 'file' || n.kind === 'risk');
  const bucketStatsMap = new Map();
  for (const n of starEligible) {
    let rec = bucketStatsMap.get(n.origBucketKey);
    if (!rec) {
      rec = {
        key: n.origBucketKey,
        label: n.origBucketLabel || n.origBucketKey,
        count: 0,
        sampledSymbols: 0,
        fileSet: new Set(),
        langs: new Set(),
        maxNodeDepW: 0,
        maxNodeDirect: 0,
        maxNodeTrans: 0
      };
      bucketStatsMap.set(n.origBucketKey, rec);
    }
    rec.count++;
    if (n.kind === 'symbol') rec.sampledSymbols++;
    if (n.file) rec.fileSet.add(n.file);
    if (n.language) rec.langs.add(n.language);
    if (n.depWeight > rec.maxNodeDepW) rec.maxNodeDepW = n.depWeight;
    if (n.directDependents > rec.maxNodeDirect) rec.maxNodeDirect = n.directDependents;
    if (n.transitiveDependents > rec.maxNodeTrans) rec.maxNodeTrans = n.transitiveDependents;
  }

  // 小项目增强：若只剩 1 个桶但存在 >= 2 个真实源文件，按真实文件拆成 2~6 个扇区，避免单色素环
  if (bucketStatsMap.size === 1 && starEligible.length > 0) {
    const fileKeys = new Set(starEligible.map(n => n.file).filter(Boolean));
    if (fileKeys.size >= 2) {
      bucketStatsMap.clear();
      for (const n of starEligible) {
        const fk = n.file || '@no-file';
        const fKey = `file::${fk}`;
        const fLbl = n.file ? basename(n.file).replace(/\.[^.]+$/, '') : '外部与标准库';
        n.origBucketKey = fKey;
        n.origBucketLabel = fLbl;
        n.bucketKey = fKey;
        n.bucketLabel = fLbl;
        n.moduleKey = n.file ? `file:${n.file}` : n.moduleKey;
        let rec = bucketStatsMap.get(fKey);
        if (!rec) {
          rec = {
            key: fKey, label: fLbl, count: 0, sampledSymbols: 0,
            fileSet: new Set(), langs: new Set(),
            maxNodeDepW: 0, maxNodeDirect: 0, maxNodeTrans: 0
          };
          bucketStatsMap.set(fKey, rec);
        }
        rec.count++;
        if (n.kind === 'symbol') rec.sampledSymbols++;
        if (n.file) rec.fileSet.add(n.file);
        if (n.language) rec.langs.add(n.language);
      }
    }
  }

  const lookupModMeta = (key) => {
    if (!key) return null;
    if (moduleDepById.has(key)) return moduleDepById.get(key);
    const tailKey = key.includes('/') ? key.split('/').pop() : key;
    if (tailKey && moduleDepById.has(tailKey)) return moduleDepById.get(tailKey);
    return null;
  };

  const matchedModIds = new Set();
  const baseBuckets = [...bucketStatsMap.values()].map(b => {
    const md = lookupModMeta(b.key);
    if (md) matchedModIds.add(md.id);
    const fullSymbols = (md && md.symbols > 0) ? md.symbols : (b.sampledSymbols || b.count);
    const fullFiles = (md && md.files > 0) ? md.files : b.fileSet.size;
    const directDependents = Math.max(b.maxNodeDirect, md ? md.direct : 0);
    const transitiveDependents = Math.max(b.maxNodeTrans, md ? md.trans : 0);
    const depWeight = clamp(Math.max(b.maxNodeDepW, md ? md.weight : 0), 0, 1);
    const languages = (md && md.languages.length) ? md.languages.slice() : [...b.langs].sort();
    return {
      key: b.key,
      label: b.label,
      count: b.count,
      fullSymbols,
      fullFiles,
      directDependents,
      transitiveDependents,
      depWeight,
      languages,
      isExternal: b.key === '@external',
      hasSampledStars: b.count > 0
    };
  });

  // 补录仅存在于 moduleGraph.modules（如 manifest 兄弟工程或未抽入 3,200 星环的小模块），确保项目清单不漏项
  for (const md of moduleDepById.values()) {
    if (matchedModIds.has(md.id)) continue;
    if (md.id === '(unknown)') continue;
    baseBuckets.push({
      key: md.id,
      label: md.id,
      count: 0,
      fullSymbols: md.symbols,
      fullFiles: md.files,
      directDependents: md.direct,
      transitiveDependents: md.trans,
      depWeight: md.weight,
      languages: md.languages.slice(),
      isExternal: false,
      hasSampledStars: false
    });
  }

  const hasDependencyRanking = baseBuckets.some(b => b.transitiveDependents > 0);
  const initialSortMode = 'dep';
  const sectorBuildRes = computeSectorLayout(baseBuckets, nodesById, ctx, moduleDepById, {
    sortMode: initialSortMode,
    pinnedKeys: []
  });
  const sectors = sectorBuildRes.sectors;
  const defaultSector = sectors.length ? sectors[0].index : 0;

  // 5) 搜索目录：覆盖全部真实 graph 符号/文件/风险点 + explore 补充符号 + 真实源文件
  const searchCatalog = [];
  const fileEntryIds = new Set();
  const knownFilePaths = new Set();
  for (const n of nodesById.values()) {
    if (n.kind === 'package') continue; // 包容器噪声不进主搜索，符号/文件/风险全量可搜
    const type = n.kind === 'file' ? 'file' : (n.kind === 'risk' ? 'risk' : 'symbol');
    searchCatalog.push({
      id: n.id,
      name: n.kind === 'file' ? (n.file || n.label) : n.name,
      nameLc: (n.kind === 'file' ? (n.file || n.label) : n.name).toLowerCase(),
      subLc: n.label.toLowerCase(),
      file: n.file,
      fileLc: (n.file || '').toLowerCase(),
      line: n.line,
      kindLabel: n.kindLabel,
      type,
      sectorIndex: n.sectorIndex,
      inGraph: n.inGraph
    });
    if (n.file) {
      knownFilePaths.add(n.file);
      if (type === 'file') fileEntryIds.add(n.file);
    }
  }
  const sourceFiles = Array.isArray(explore.sourceFiles) ? explore.sourceFiles : [];
  const pushFileEntry = (path, lang) => {
    const p = String(path || '');
    if (!p || p === '?' || fileEntryIds.has(p)) return;
    fileEntryIds.add(p);
    knownFilePaths.add(p);
    searchCatalog.push({
      id: `file:${p}`,
      name: p,
      nameLc: p.toLowerCase(),
      subLc: basename(p).toLowerCase(),
      file: p,
      fileLc: p.toLowerCase(),
      line: null,
      kindLabel: lang || fileExtLang(p) || '源文件',
      type: 'file',
      virtualFile: !nodesById.has(`file:${p}`),
      sectorIndex: sectors.findIndex(s => p.startsWith(s.key)) >= 0 ? sectors.findIndex(s => p.startsWith(s.key)) : defaultSector,
      inGraph: nodesById.has(`file:${p}`)
    });
  };
  for (const sf of sourceFiles) {
    if (sf && (sf.path || sf.file)) pushFileEntry(sf.path || sf.file, sf.language);
  }
  for (const fp of knownFilePaths) pushFileEntry(fp, fileExtLang(fp));

  const defaultFocalId = (() => {
    const inGraphNodes = [...nodesById.values()].filter(n => n.inGraph && n.kind !== 'package');
    const localPool = inGraphNodes.filter(n => n.file && n.file !== '?' && !n.isExternal);
    const pool = localPool.length ? localPool : (inGraphNodes.length ? inGraphNodes : [...nodesById.values()]);
    const scoreOf = (n) => (n.kind === 'symbol' ? 100 : 0)
      + (n.file && n.file !== '?' && !n.isExternal ? 350 : -450)
      + n.callOut * 22 + n.callIn * 16
      + Math.min(n.relIn || 0, n.relOut || 0) * 5
      + Math.min(n.effDegree, 40) * 1.5
      + (n.isHotspot && n.kind === 'symbol' ? Math.max(30, 120 - (n.hotspotRank >= 0 ? n.hotspotRank * 10 : 0)) : 0);
    const ranked = pool.slice().sort((a, b) => scoreOf(b) - scoreOf(a));
    const withRel = ranked.find(n => n.effDegree > 0);
    if (withRel) return withRel.id;
    return ranked.length ? ranked[0].id : '';
  })();

  const truncated = !!(graph.truncated === true);
  const exploreTruncated = !!(explore.truncated === true);

  // 6) 全量本地函数/符号被依赖排行（按真实 fanIn / callIn 与跨模块调用数排序，供「排行 -> 函数排行」一眼看清谁被依赖最多）
  const rankedSymbols = [];
  for (const n of nodesById.values()) {
    if (n.kind !== 'symbol' || !n.file || n.file === '?' || n.isExternal) continue;
    const ins = inEdges.get(n.id) || [];
    const extMods = new Set();
    let confirmedIn = 0;
    let candidateIn = 0;
    for (const e of ins) {
      if (e.kind !== 'calls') continue;
      const src = nodesById.get(e.source);
      const srcMod = src ? (src.origBucketKey || src.moduleKey) : '';
      if (srcMod && srcMod !== (n.origBucketKey || n.moduleKey)) extMods.add(srcMod);
      const isCand = (e.confidence != null && e.confidence < LOW_CONF_THRESHOLD) || hasBadReasonKeyword(e.reason);
      if (isCand) candidateIn++;
      else confirmedIn++;
    }
    const fanIn = Math.max(typeof n.fanIn === 'number' ? n.fanIn : 0, n.callIn || 0);
    const fanOut = Math.max(typeof n.fanOut === 'number' ? n.fanOut : 0, n.callOut || 0);
    if (fanIn <= 0 && fanOut <= 0 && (n.inDegree + n.outDegree) <= 0) continue;
    rankedSymbols.push({
      id: n.id,
      name: n.name,
      file: n.file,
      line: n.line,
      language: n.language,
      moduleKey: n.origBucketKey || n.moduleKey || '',
      moduleLabel: n.origBucketLabel || n.bucketLabel || '',
      fanIn,
      fanOut,
      totalCalls: fanIn + fanOut,
      extCallerModules: extMods.size,
      confirmedIn,
      candidateIn,
      inDegree: n.inDegree || 0,
      outDegree: n.outDegree || 0
    });
  }
  rankedSymbols.sort((a, b) =>
    (b.fanIn - a.fanIn)
    || (b.extCallerModules - a.extCallerModules)
    || (b.totalCalls - a.totalCalls)
    || a.name.localeCompare(b.name)
  );

  const model = {
    raw: rawSnapshot,
    meta,
    summary: {
      nodeCount: typeof summaryRaw.nodeCount === 'number' ? summaryRaw.nodeCount : nodesById.size,
      edgeCount: typeof summaryRaw.edgeCount === 'number' ? summaryRaw.edgeCount : edges.length,
      symbolCount: typeof summaryRaw.symbolCount === 'number' ? summaryRaw.symbolCount : [...nodesById.values()].filter(n => n.kind === 'symbol').length,
      sourceFileCount: typeof summaryRaw.sourceFileCount === 'number' ? summaryRaw.sourceFileCount : knownFilePaths.size,
      callEdgeCount: (graph.summary && graph.summary.callEdgeCount) || edges.filter(e => e.kind === 'calls').length,
      bridgeEdgeCount: (graph.summary && graph.summary.bridgeEdgeCount) || edges.filter(e => e.kind === 'bridges').length,
      unresolvedSiteCount: (graph.summary && graph.summary.unresolvedSiteCount) || 0
    },
    polyglotBridges: rawSnapshot.polyglotBridges || null,
    graphSummary: graph.summary || null,
    truncated,
    exploreTruncated,
    graphNodesTotal: graphNodes.length,
    exploreSymbolCount: exploreSymbols.length,
    exploreOnlyCount: exploreOnlyCount.n,
    sectors,
    allModules: sectorBuildRes.allModules,
    rankedSymbols: rankedSymbols.slice(0, 120),
    sectorSortMode: initialSortMode,
    pinnedModuleKeys: [],
    hasDependencyRanking,
    _baseBuckets: baseBuckets,
    _bucketCtx: ctx,
    _moduleDepById: moduleDepById,
    nodesById,
    exploreOnlyIds: new Set([...nodesById.values()].filter(n => !n.inGraph).map(n => n.id)),
    edges,
    inEdges,
    outEdges,
    hotspots,
    quickHotspots,
    entryList,
    searchCatalog,
    defaultFocalId,
    ambientChords: buildAmbientChords({ sectors, nodesById, edges }),
    isSmallProject: (typeof summaryRaw.symbolCount === 'number' ? summaryRaw.symbolCount : exploreSymbols.length || starEligible.length) < 250
  };
  return model;
}

/**
 * 提取全仓环境星丛网络（180~240 条真实 calls / imports / related 边）：
 * - 优先挑选跨模块 / 跨扇区连接，把整张星环编织在一起；
 * - 按源扇区轮转均衡抽样（确定性 hash 排序，非伪随机），保证背景神经网覆盖整个星环而不是挤在一角；
 * - 绝不编造边：小仓库真实边不足 240 时如实返回实际可用数量。
 */
export function buildAmbientChords({ sectors, nodesById, edges }) {
  if (!sectors || !sectors.length || !edges || !edges.length) return [];
  const S = sectors.length;
  const seenPair = new Set();
  const bySourceSector = Array.from({ length: S }, () => []);

  for (const e of edges) {
    if (!RELATION_KINDS.has(e.kind)) continue;
    if (!e.source || !e.target || e.source === e.target) continue;
    const ns = nodesById.get(e.source), nt = nodesById.get(e.target);
    if (!ns || !nt) continue;
    if (ns.kind === 'package' || nt.kind === 'package') continue;
    const pKey = e.source < e.target ? `${e.source}\n${e.target}` : `${e.target}\n${e.source}`;
    if (seenPair.has(pKey)) continue;
    seenPair.add(pKey);
    const si = typeof ns.sectorIndex === 'number' ? ns.sectorIndex : 0;
    const crossSector = ns.sectorIndex !== nt.sectorIndex;
    const crossModule = !!(ns.moduleKey && nt.moduleKey && ns.moduleKey !== nt.moduleKey);
    const rank = (crossSector ? 0 : (crossModule ? 1 : 2)) * 1000000000
      - ((e.kind === 'calls' || e.kind === 'bridges') ? 500000000 : 0)
      + hashStr('amb:' + (e.edgeKey || e.edgeIndex));
    bySourceSector[si >= 0 && si < S ? si : 0].push({ e, ns, nt, crossSector, crossModule, rank });
  }

  for (const bucket of bySourceSector) {
    bucket.sort((a, b) => a.rank - b.rank);
  }

  const picked = [];
  const used = new Set();

  // 三轮优先级池：先跨扇区，再跨模块，最后同模块补充（每轮均按源扇区轮转保证全网均匀分布）
  for (const tier of [0, 1, 2]) {
    const pos = bySourceSector.map(arr => arr.findIndex(x => tier === 0 ? x.crossSector : (tier === 1 ? (x.crossSector || x.crossModule) : true)));
    for (let i = 0; i < pos.length; i++) if (pos[i] < 0) pos[i] = bySourceSector[i].length;

    let addedInPass = true;
    while (addedInPass && picked.length < MAX_AMBIENT_CHORDS) {
      addedInPass = false;
      for (let s = 0; s < S && picked.length < MAX_AMBIENT_CHORDS; s++) {
        const arr = bySourceSector[s];
        let p = pos[s];
        while (p < arr.length) {
          const item = arr[p++];
          const tierOk = tier === 0 ? item.crossSector : (tier === 1 ? (item.crossSector || item.crossModule) : true);
          if (!tierOk || used.has(item)) continue;
          used.add(item);
          pos[s] = p;
          picked.push({
            sourceId: item.e.source,
            targetId: item.e.target,
            kind: item.e.kind,
            sector: s
          });
          addedInPass = true;
          break;
        }
        pos[s] = p;
      }
    }
    if (picked.length >= MAX_AMBIENT_CHORDS) break;
  }
  return picked.slice(0, MAX_AMBIENT_CHORDS);
}

/** 计算焦点星体沿三维环面法线的浮雕高度：log1p(degree) * 6.5 叠加 depWeight 浮雕（被依赖越多底座库浮雕越高） */
export function computeHubRelief(node) {
  const degree = Math.max(0, ((node && node.inDegree) || 0) + ((node && node.outDegree) || 0));
  const dw = clamp((node && node.depWeight) || 0, 0, 1);
  return { degree, relief: Math.min(MAX_HUB_RELIEF, Math.log1p(degree) * 6.5) + dw * 26 };
}

/** 解析节点真实所在的扇区索引（用于把不在静态抽样中的符号放进对应扇区星槽） */
function sectorIndexForNode(model, node) {
  if (node && typeof node.sectorIndex === 'number' && model.sectors[node.sectorIndex]) return node.sectorIndex;
  const b = deriveRawBucket(node || { file: '' }, { modules: [], multiLang: model.meta.languages.length > 1 });
  const hit = model.sectors.find(s => s.key === b.key || s.key === node?.bucketKey);
  return hit ? hit.index : 0;
}

/**
 * 计算三维星环粒子排布计划（纯数据、确定性）：
 * - 最多 4,000 颗粒子（含预留的 CONTEXT_SLOTS 个动态上下文星槽）；
 * - 静态真实星优先：Git 变更符号 -> 热点 -> 高连接度符号 -> 均衡覆盖各模块；
 * - 小仓库（<250 符号）把全部真实符号渲染为 size 1.6~2.8 的明亮主星，并补充 isAmbient 环境星尘；
 * - 环境星尘只携带 sector 颜色，不绑定任何符号名、不可点击。
 */
export function buildStarPlan(model, dcState = null) {
  const budgetForReal = MAX_STARS - CONTEXT_SLOTS;
  const eligible = [...model.nodesById.values()].filter(n => n.kind === 'symbol' || n.kind === 'file' || n.kind === 'risk');

  const scored = eligible.map(n => {
    const changed = dcState ? dcState.isNodeChanged(n) : false;
    const deg = (n.inDegree || 0) + (n.outDegree || 0);
    let score = Math.min(20000, deg * 25);
    if (n.kind === 'symbol') score += 50000;
    if (n.entryPoint) score += 150000;
    if (n.isHotspot || n.hotspotRank >= 0) score += 800000 - (n.hotspotRank >= 0 ? n.hotspotRank * 100 : 0);
    if ((n.depWeight || 0) > 0) score += Math.round((n.depWeight || 0) * 120000);
    if (changed) score += 50000000;
    return { n, score, changed };
  }).sort((a, b) => b.score - a.score || a.n.id.localeCompare(b.n.id));

  // 保证扇区覆盖均衡：先取高分，再对超大长尾按扇区配额均衡填充（每扇区至少分到其比例名额）
  const realStars = [];
  const chosenIds = new Set();
  const secQuota = new Map(model.sectors.map(s => [s.index, Math.max(2, Math.floor(budgetForReal * (s.count / Math.max(1, eligible.length))))]));
  const secUsed = new Map();

  // 第一遍：每扇区按分数顺序填充其比例配额（保证彩色扇区都有丰富真实星）
  for (const item of scored) {
    const si = item.n.sectorIndex;
    const used = secUsed.get(si) || 0;
    const quota = secQuota.get(si) || 0;
    if (realStars.length >= budgetForReal) break;
    if (used < quota) {
      chosenIds.add(item.n.id);
      realStars.push(item.n);
      secUsed.set(si, used + 1);
    }
  }
  // 第二遍：剩余名额按全局优先级补齐（变更符号、热点、高连接符号优先）
  for (const item of scored) {
    if (realStars.length >= budgetForReal) break;
    if (!chosenIds.has(item.n.id)) {
      chosenIds.add(item.n.id);
      realStars.push(item.n);
    }
  }

  const realStarCount = realStars.length;
  const ambientBudget = Math.max(0, budgetForReal - realStarCount);
  const targetAmbient = model.isSmallProject || realStarCount < 1600
    ? Math.min(ambientBudget, Math.max(0, 3500 - realStarCount))
    : 0;

  // 为每个真实星生成确定性的环面三维坐标（同一 symbol id 位置恒定，切焦点时星体不跳动）
  const computePlacement = (node, rnd, isSmall) => {
    const si = sectorIndexForNode(model, node);
    const sec = model.sectors[si] || { uStart: -Math.PI, uEnd: Math.PI, index: 0 };
    const span = Math.max(0.08, sec.uEnd - sec.uStart);
    const pad = Math.min(0.035, span * 0.08);
    const u = lerp(sec.uStart + pad, sec.uEnd - pad, rnd());
    const dw = clamp(node.depWeight || 0, 0, 1);
    const isHub = isSmall ? 1 : ((node.isHotspot || node.kind !== 'symbol' || (node.inDegree + node.outDegree) >= 14) ? 1 : 0);
    const v = isHub ? (0.32 + (rnd() - 0.5) * 0.62) : rnd() * TAU;
    const shell = 0.70 + 0.36 * Math.pow(rnd(), 0.55);
    const rr = R_MINOR * shell;
    const radial = R_MAJOR + rr * Math.cos(v);
    const baseSize = isSmall
      ? (1.6 + rnd() * 1.2)
      : (isHub ? (1.55 + rnd() * 0.95) : (0.85 + Math.pow(rnd(), 1.7) * 1.1));
    const size = baseSize * (0.86 + dw * 0.28);
    const mixT = clamp(0.5 + 0.5 * Math.sin(u * 7 + v) + (rnd() - 0.5) * 0.35, 0, 1);
    // 三维体积浮雕：高连接度与底座反向依赖共同抬升沿法线高度，0 依赖叶子项目柔和退后
    const { degree, relief } = computeHubRelief(node);
    const baseY = rr * Math.sin(v) * (isHub ? 0.66 : 0.86);
    const y = baseY + relief - (degree <= 1 && !isHub ? 3.2 : 0);
    return { x: radial * Math.cos(u), y, z: radial * Math.sin(u), u, v, relief, degree, depWeight: dw, sector: si, size, hub: isHub, mixT, isAmbient: false, nodeId: node.id };
  };

  const stars = realStars.map(node => {
    const rnd = mulberry32(hashStr('star:' + node.id));
    return computePlacement(node, rnd, model.isSmallProject);
  });

  const ambient = [];
  if (targetAmbient > 0 && model.sectors.length) {
    const rnd = mulberry32(9917);
    const totalSecCount = model.sectors.reduce((s, sec) => s + sec.count, 0) || 1;
    for (let i = 0; i < targetAmbient; i++) {
      // 按扇区真实节点占比分布环境星尘
      let pick = rnd() * totalSecCount;
      let si = 0;
      for (let k = 0; k < model.sectors.length; k++) {
        pick -= model.sectors[k].count;
        if (pick <= 0) { si = k; break; }
        si = k;
      }
      const sec = model.sectors[si];
      const u = lerp(sec.uStart - 0.012, sec.uEnd + 0.012, rnd());
      const v = rnd() * TAU;
      const shell = 0.70 + 0.36 * Math.pow(rnd(), 0.55);
      const rr = R_MINOR * shell;
      const radial = R_MAJOR + rr * Math.cos(v);
      const mixT = clamp(0.5 + 0.5 * Math.sin(u * 7 + v) + (rnd() - 0.5) * 0.3, 0, 1);
      ambient.push({
        x: radial * Math.cos(u), y: rr * Math.sin(v), z: radial * Math.sin(u),
        u, v, sector: si, size: 0.72 + rnd() * 0.85, hub: 0, mixT,
        isAmbient: true, baseAlpha: 0.18, nodeId: null, depWeight: 0
      });
    }
  }

  return {
    realStars: stars,   // 全部真实实体星（含 nodeId）
    ambientStars: ambient,
    staticRealCount: stars.length,
    contextSlotCount: CONTEXT_SLOTS,
    totalCapacity: stars.length + ambient.length + CONTEXT_SLOTS,
    computePlacement
  };
}

/** 外部化放置计算，供 torus-canvas 给上下文星槽赋真实节点位置 */
export function computeStarPlacementForNode(model, node) {
  const si = sectorIndexForNode(model, node);
  const sec = model.sectors[si] || { uStart: -Math.PI, uEnd: Math.PI, index: 0 };
  const rnd = mulberry32(hashStr('ctx:' + node.id));
  const span = Math.max(0.08, sec.uEnd - sec.uStart);
  const pad = Math.min(0.035, span * 0.08);
  const u = lerp(sec.uStart + pad, sec.uEnd - pad, rnd());
  const v = 0.32 + (rnd() - 0.5) * 0.9;
  const shell = 0.76 + 0.28 * rnd();
  const rr = R_MINOR * shell;
  const radial = R_MAJOR + rr * Math.cos(v);
  const { degree, relief } = computeHubRelief(node);
  const dw = clamp(node.depWeight || 0, 0, 1);
  const y = rr * Math.sin(v) * 0.66 + Math.max(relief, 14);
  return {
    x: radial * Math.cos(u), y, z: radial * Math.sin(u),
    u, v, relief: Math.max(relief, 14), degree, depWeight: dw, sector: si,
    size: (model.isSmallProject ? (1.8 + rnd() * 0.8) : (1.9 + rnd() * 0.6)) * (0.92 + dw * 0.26),
    hub: 1, mixT: rnd(),
    isAmbient: false, nodeId: node.id
  };
}

/* ==================== detect-changes 真实结果接入 ==================== */

function normRiskLevel(dc) {
  const raw = (typeof dc?.risk === 'string' ? dc.risk : (dc?.risk?.overallRisk || dc?.overallRisk || dc?.summary?.riskLevel || '')) + '';
  const v = raw.toLowerCase();
  if (v.includes('critical') || v === '严重') return 'critical';
  if (v.includes('high') || v === '高') return 'high';
  if (v.includes('medium') || v === 'mid' || v === '中') return 'medium';
  if (v.includes('low') || v === '低') return 'low';
  return 'low';
}

export const RISK_LABELS = { low: '低风险', medium: '中风险', high: '高风险', critical: '严重风险' };

const PART_ZH = {
  signature: '函数/类型签名变更',
  body: '内部逻辑/实现调整',
  abi: '跨语言 FFI / ABI 声明变更',
  visibility: '可见性修饰变更',
  condition: '条件编译分支变更',
  delete: '符号/文件删除',
  unknown: '改动块未能细分'
};

const CHANGE_KIND_ZH = { modified: '修改', added: '新增', deleted: '删除', renamed: '重命名' };

export function translateChangeKinds(kinds) {
  if (!Array.isArray(kinds) || !kinds.length) return '修改';
  return kinds.map(k => CHANGE_KIND_ZH[String(k).toLowerCase()] || String(k)).join(' / ');
}

export function translateChangeParts(parts) {
  if (!Array.isArray(parts) || !parts.length) return '';
  return parts.map(p => PART_ZH[p] || String(p)).join('、');
}

function normalizePath(p) {
  return String(p || '').replace(/\\/g, '/').replace(/^\.\//, '').replace(/\/+/g, '/');
}

/** 路径匹配兼容「子目录快照 + Git 根 detect-changes」：crates/foo/src/lib.rs 与 src/lib.rs 视为同一真实文件 */
function pathMatches(a, b) {
  const pa = normalizePath(a), pb = normalizePath(b);
  if (!pa || !pb) return false;
  return pa === pb || pa.endsWith('/' + pb) || pb.endsWith('/' + pa);
}

export function applyDetectChanges(dcRaw, model) {
  const dc = dcRaw && typeof dcRaw === 'object' ? dcRaw : {};
  const risk = normRiskLevel(dc);
  const rawFiles = Array.isArray(dc.changedFiles) ? dc.changedFiles : [];
  const changedFiles = rawFiles.map(f => {
    if (typeof f === 'string') return { path: f, changeKind: 'modified', hunkCount: null };
    return {
      path: f?.path || f?.file || f?.relativePath || '',
      changeKind: f?.changeKind || 'modified',
      hunkCount: typeof f?.hunkCount === 'number' ? f.hunkCount : null
    };
  }).filter(f => f.path);

  const summary = dc.summary || {};
  const changedFileCount = typeof summary.changedFileCount === 'number' ? summary.changedFileCount
    : (typeof summary.totalFileChangeCount === 'number' ? summary.totalFileChangeCount : changedFiles.length);
  const totalFileChangeCount = typeof summary.totalFileChangeCount === 'number' ? summary.totalFileChangeCount : changedFileCount;
  const untrackedCount = Array.isArray(dc.untrackedFiles) ? dc.untrackedFiles.length : (summary.untrackedFileCount || 0);

  const rawSyms = Array.isArray(dc.changedSymbols) ? dc.changedSymbols : [];
  const changedSymbols = [];
  for (const s of rawSyms) {
    if (!s || typeof s !== 'object') continue;
    const kinds = Array.isArray(s.changeKinds) ? s.changeKinds : (s.changeKind ? [s.changeKind] : ['modified']);
    const parts = s.change && Array.isArray(s.change.parts) ? s.change.parts : [];
    changedSymbols.push({
      id: s.id ? String(s.id) : '',
      name: s.name || (s.id ? String(s.id).split('::').pop() : basename(s.file || '')),
      kind: s.kind || 'symbol',
      file: s.file || '',
      line: typeof s.line === 'number' && s.line > 0 ? s.line : null,
      lineEnd: typeof s.lineEnd === 'number' && s.lineEnd > 0 ? s.lineEnd : null,
      changeKinds: kinds,
      changeKindZh: translateChangeKinds(kinds),
      changePartZh: translateChangeParts(parts) || translateChangeKinds(kinds),
      changeParts: parts,
      hunkCount: typeof s.hunkCount === 'number' ? s.hunkCount : null,
      callerCount: typeof s.callerCount === 'number' ? s.callerCount : null,
      risk: s.risk ? String(s.risk).toLowerCase() : null
    });
  }

  const reviewChecklist = Array.isArray(dc.reviewChecklist) ? dc.reviewChecklist.map(String) : [];
  const recommendedFollowups = Array.isArray(dc.recommendedFollowups) ? dc.recommendedFollowups.map(String) : [];
  const cautions = Array.isArray(dc.cautions) ? dc.cautions.map(String) : [];
  const riskReasons = Array.isArray(dc.risk?.overallRiskReasons) ? dc.risk.overallRiskReasons.map(String)
    : (Array.isArray(dc.overallRiskReasons) ? dc.overallRiskReasons.map(String) : []);

  // 把 Git 变更映射到当前快照的真实节点 id（支持命名空间不同的 id、file+line 重叠、file+name 匹配）
  const nodeIdSet = new Set();
  const nodeSymbolIds = new Set(); // 精确符号级命中（用于徽标 Git 改动 / 射线优先）
  const orderedSymbolNodeIds = [];  // 保持 detect-changes 返回顺序的去重节点 id 列表
  const symbolChangeMap = new Map();

  function markNode(rec, isSymbolHit, cs) {
    if (!rec) return;
    nodeIdSet.add(rec.id);
    if (isSymbolHit) {
      if (!nodeSymbolIds.has(rec.id)) {
        nodeSymbolIds.add(rec.id);
        orderedSymbolNodeIds.push(rec.id);
      }
      symbolChangeMap.set(rec.id, cs || symbolChangeMap.get(rec.id) || null);
    }
  }

  for (const cs of changedSymbols) {
    // 1) id 直接命中或去命名空间后命中
    let direct = cs.id ? model.nodesById.get(cs.id) : null;
    if (!direct && cs.id && cs.id.includes('::symbol:')) {
      const stripped = cs.id.slice(cs.id.indexOf('::symbol:') + 2);
      direct = model.nodesById.get(stripped) || null;
    }
    if (direct) { markNode(direct, true, cs); continue; }

    // 2) file + line 区间匹配（同一真实文件内）
    const candidates = [];
    for (const n of model.nodesById.values()) {
      if (n.kind !== 'symbol') continue;
      if (!pathMatches(n.file, cs.file)) continue;
      const inRange = cs.line != null && (
        (n.line != null && n.line >= cs.line && n.line <= (cs.lineEnd || cs.line + 2)) ||
        (n.endLine != null && cs.line >= n.line && cs.line <= n.endLine) ||
        (n.line != null && Math.abs(n.line - cs.line) <= 3)
      );
      if (inRange || (cs.name && (n.name === cs.name || n.label === cs.name))) candidates.push(n);
    }
    if (candidates.length) {
      const exactName = candidates.filter(n => n.name === cs.name || n.label === cs.name);
      (exactName.length ? exactName : candidates).forEach(n => markNode(n, true, cs));
    }
  }

  // 变更文件命中集合（用于 file 节点与变更文件徽标提示）
  const impact = (dc.impact && typeof dc.impact === 'object') ? dc.impact : null;
  if (impact && Array.isArray(impact.matchedIds)) {
    impact.matchedIds.forEach((mid, idx) => {
      if (!mid) return;
      const rec = model.nodesById.get(String(mid));
      if (rec) markNode(rec, true, changedSymbols[idx] || null);
    });
  }
  const changedFileList = changedFiles.map(f => f.path);
  // 文件级变更（如纯文档/未知 hunk 无 changedSymbols 时）也要能在文件节点上体现
  function isFileChanged(file) {
    if (!file) return false;
    return changedFileList.some(cf => pathMatches(file, cf));
  }
  for (const n of model.nodesById.values()) {
    if (n.kind === 'file' && isFileChanged(n.file)) markNode(n, false);
  }

  return {
    raw: dc,
    risk,
    riskLabel: RISK_LABELS[risk] || risk,
    changedFiles,
    changedFileCount,
    totalFileChangeCount,
    untrackedCount,
    changedSymbols,
    changedSymbolCount: typeof summary.changedSymbolCount === 'number' ? summary.changedSymbolCount : changedSymbols.length,
    symbolNodeIds: orderedSymbolNodeIds,
    getChangeByNodeId(id) { return symbolChangeMap.get(id) || null; },
    unknownHunkCount: typeof summary.unknownHunkCount === 'number' ? summary.unknownHunkCount : (Array.isArray(dc.unknownHunks) ? dc.unknownHunks.length : 0),
    reviewChecklist,
    recommendedFollowups,
    cautions,
    riskReasons,
    impact,
    schemaVersion: dc.schemaVersion || '',
    isNodeChanged(node) {
      if (!node) return false;
      if (nodeSymbolIds.has(node.id)) return true;
      // 符号级变更存在时优先符号级命中；对无符号映射的变更文件，若变更符号为空则按文件命中
      if (!nodeSymbolIds.size) return isFileChanged(node.file);
      return node.kind !== 'symbol' && nodeIdSet.has(node.id);
    },
    isSymbolChanged(node) {
      return !!node && nodeSymbolIds.has(node.id);
    },
    isFileChanged,
    getSymbolChangeInfo(node) {
      if (!node) return null;
      return changedSymbols.find(cs =>
        (node.file && pathMatches(node.file, cs.file) && cs.line != null && node.line != null && Math.abs(cs.line - node.line) <= 3) ||
        (cs.name && (cs.name === node.name || cs.name === node.label) && (!node.file || pathMatches(node.file, cs.file)))
      ) || null;
    }
  };
}

/** 计算单条关系条目的排序权重（与星环光束优先级一致：变更/告警 > 待核对 > 跨模块 > 高置信） */
function priorityRank(item) {
  let rank = 0;
  if (item.changed) rank += 1000;
  if (item.alert) rank += 600;
  if (item.category === 'candidate') rank += item.reviewed ? 150 : 500;
  else if (item.category === 'boundary') rank += 320;
  else rank += 200;
  if (item.confidence != null) rank += Math.round(item.confidence * 40);
  return rank;
}

function chordTipKind(item) {
  const dir = item.direction === 'in' ? '上游调用方' : '下游依赖';
  if (item.isRisk) return '风险节点关联';
  if (item.isTest) return '关联测试 · 直接覆盖链路';
  if (item.isFfi) return 'FFI / 跨语言边界';
  if (item.category === 'candidate') return item.reviewed ? `已核对 · ${dir}` : `待核对 · ${dir}`;
  if (item.category === 'boundary') {
    if (item.crossLang) return '跨语言 / 外部模块依赖';
    if (item.crossModule) return item.edgeKind === 'related' ? '跨模块类型/引用关联' : '跨模块调用依赖';
    return item.edgeKind === 'calls' ? `调用关联 · ${dir}` : '类型/结构关联';
  }
  return `高置信调用 · ${dir}`;
}

function catNumOf(category) {
  return category === 'confirmed' ? 0 : (category === 'candidate' ? 1 : 2);
}

/** 构造单条真实关系条目（1-hop 与 2-hop 共用同一字段契约，绝不伪造字段） */
function buildRelationItem(model, focal, edge, direction, ctxInfo, dcState, checkedMap, overrides = {}) {
  const otherId = overrides.otherId || (direction === 'in' ? edge.source : edge.target);
  const other = model.nodesById.get(otherId);
  if (!other || otherId === focal.id) return null;
  const cls = classifyRelation(focal, other, edge, ctxInfo);
  const key = overrides.key || `${direction}:${edge.edgeIndex}:${otherId}`;
  const edgeSource = edge.source != null ? String(edge.source) : (direction === 'in' ? otherId : focal.id);
  const edgeTarget = edge.target != null ? String(edge.target) : (direction === 'in' ? focal.id : otherId);
  const skey = stableCheckKey(edgeSource, edgeTarget, edge.kind || 'calls');
  const reviewed = cls.category === 'candidate' && !!(checkedMap[key] || checkedMap[skey]);
  const fileLine = other.file
    ? (other.line ? `${other.file}:${other.line}` : other.file)
    : (other.isExternal ? '外部 / 标准库符号' : (other.file === '' ? '未定位本地文件' : String(other.file)));
  const item = {
    key,
    stableKey: skey,
    otherId,
    edgeIndex: edge.edgeIndex,
    direction,
    name: other.kind === 'file' ? (other.file || other.label) : other.name,
    fullLabel: other.fullLabel || other.label,
    file: other.file,
    line: other.line,
    fileLine,
    edgeKind: edge.kind,
    bridgeKind: edge.bridgeKind || '',
    sourceLanguage: edge.sourceLanguage || '',
    targetLanguage: edge.targetLanguage || '',
    externalName: edge.externalName || '',
    confidence: cls.confidence,
    rawReason: edge.reason || '',
    reasonZh: translateReason(edge.reason, cls.confidence, edge.kind),
    baseName: other.name,
    category: cls.category,
    isTest: cls.isTest,
    isFfi: cls.isFfi,
    isRisk: cls.isRisk,
    crossModule: cls.crossModule,
    crossLang: cls.crossLang,
    changed: dcState ? dcState.isNodeChanged(other) : false,
    reviewed,
    alert: cls.alert,
    otherKind: other.kind,
    symKindLabel: other.kindLabel,
    sectorIndex: other.sectorIndex,
    inGraph: other.inGraph
  };
  item.chordPriority = priorityRank(item);
  item.tipKind = chordTipKind(item);
  return Object.assign(item, overrides);
}

function toChord(item, hop = 1) {
  return {
    itemKey: item.key,
    otherId: item.otherId,
    direction: item.direction,
    hop,
    viaId: item.viaId || null,
    cat: catNumOf(item.category),
    catKey: item.category,
    tipName: item.name,
    tipKind: item.tipKind,
    tipColor: item.category === 'candidate' ? (item.reviewed ? '#34d399' : '#fbbf24') : (item.category === 'boundary' ? (item.alert ? '#ff4d6d' : '#2dd4bf') : '#e2f5ff'),
    isTest: item.isTest,
    isFfi: item.isFfi,
    bridgeKind: item.bridgeKind || '',
    externalName: item.externalName || '',
    alert: item.alert,
    crossModule: item.crossModule,
    changed: item.changed,
    checked: !!item.reviewed,
    fileLine: item.fileLine,
    reasonZh: item.reasonZh,
    rawReason: item.rawReason,
    confidence: item.confidence
  };
}

/**
 * 计算真实 2 跳间接邻居（从 Top 1-hop 桥接星向外再走一跳真实 calls/imports/related 边）：
 * - 严格排除焦点自身与全部 1-hop 直接邻居（零重复）；
 * - 优先从当前渲染的 1-hop 命中星辐射，最多 36 条细 filament；
 * - 若某符号只有 1 条直接边，也能沿这条边看到它真实的二跳波及网络。
 */
function computeHop2Items(model, focal, chords, inItems, outItems, ctxInfo, dcState, checkedMap) {
  const directIds = new Set([focal.id]);
  for (const it of inItems) directIds.add(it.otherId);
  for (const it of outItems) directIds.add(it.otherId);
  if (!inItems.length && !outItems.length) return [];

  const chordOtherIds = new Set(chords.map(c => c.otherId));
  const nameById = new Map();
  for (const it of [...inItems, ...outItems]) if (!nameById.has(it.otherId)) nameById.set(it.otherId, it.name);

  // 桥接节点顺序：优先已在星环上绘制的 1-hop 光束终点（前 48），再交替补齐上/下游高优先级邻居
  const bridges = [];
  const bridgeSeen = new Set();
  const pushBridge = (id) => {
    if (!id || bridgeSeen.has(id)) return;
    bridgeSeen.add(id);
    bridges.push(id);
  };
  for (const c of chords) { if (bridges.length < 28) pushBridge(c.otherId); }
  for (let i = 0; bridges.length < 28 && i < Math.max(inItems.length, outItems.length); i++) {
    if (inItems[i]) pushBridge(inItems[i].otherId);
    if (bridges.length < 28 && outItems[i]) pushBridge(outItems[i].otherId);
  }

  const candidates = new Map(); // tid -> { id, bestScore, bestVia, bestEdge, bestEdgeDir, bridgeSet }
  const MAX_TRACKED = 260;

  for (const viaId of bridges) {
    const adjacency = [];
    for (const e of (model.outEdges.get(viaId) || [])) if (RELATION_KINDS.has(e.kind) && e.target !== viaId) adjacency.push(e);
    for (const e of (model.inEdges.get(viaId) || [])) if (RELATION_KINDS.has(e.kind) && e.source !== viaId) adjacency.push(e);
    if (adjacency.length > 200) {
      adjacency.sort((a, b) => (a.kind === 'calls' ? 0 : 1) - (b.kind === 'calls' ? 0 : 1) || (b.confidence || 0) - (a.confidence || 0));
    }
    const localSeen = new Set();
    for (let i = 0; i < adjacency.length && i < 600; i++) {
      const edge = adjacency[i];
      const tid = edge.source === viaId ? edge.target : edge.source;
      if (directIds.has(tid) || localSeen.has(tid)) continue;
      localSeen.add(tid);

      let entry = candidates.get(tid);
      if (!entry) {
        if (candidates.size >= MAX_TRACKED) continue; // 有界候选池：桥接按优先级遍历，先到的优质邻居优先占位
        const targetNode = model.nodesById.get(tid);
        if (!targetNode || targetNode.kind === 'package') continue;
        entry = { id: tid, bestScore: -1, bestVia: viaId, bestEdge: edge, bestEdgeDir: null, bridgeSet: new Set() };
        candidates.set(tid, entry);
      }
      entry.bridgeSet.add(viaId);
      const edgeDir = edge.source === viaId ? 'out' : 'in';
      const crossMod = focal.moduleKey && (model.nodesById.get(tid)?.moduleKey !== focal.moduleKey);
      const changed = dcState && dcState.isNodeChanged(model.nodesById.get(tid)) ? 120 : 0;
      const sc = (edge.kind === 'calls' ? 60 : (edge.kind === 'imports' ? 42 : 30))
        + (edge.confidence != null ? Math.round(edge.confidence * 30) : 20)
        + (crossMod ? 45 : 0) + changed
        + (chordOtherIds.has(viaId) ? 50 : 0);
      if (sc > entry.bestScore) {
        entry.bestScore = sc;
        entry.bestVia = viaId;
        entry.bestEdge = edge;
        entry.bestEdgeDir = edgeDir;
      }
    }
  }

  const ranked = [...candidates.values()].map(en => ({
    ...en,
    score: en.bestScore + Math.min(en.bridgeSet.size, 4) * 12
  })).sort((a, b) => b.score - a.score || String(a.id).localeCompare(String(b.id))).slice(0, MAX_HOP2_CHORDS);

  const out = [];
  for (const en of ranked) {
    const viaNameRaw = nameById.get(en.bestVia) || en.bestVia;
    const viaShort = viaNameRaw.length > 18 ? viaNameRaw.slice(0, 17) + '…' : viaNameRaw;
    const item = buildRelationItem(model, focal, en.bestEdge, en.bestEdgeDir || 'out', ctxInfo, dcState, checkedMap, {
      key: `hop2:${en.bestVia}:${en.id}`,
      otherId: en.id,
      hop: 2,
      viaId: en.bestVia,
      viaName: viaNameRaw,
      chordPriority: en.score
    });
    if (!item) continue;
    item.reasonZh = `经 ${viaShort} 二跳波及 · ${item.reasonZh}`;
    item.tipKind = `2 跳间接波及 · 经 ${viaShort}`;
    out.push(item);
  }
  // 同名消歧（避免标签悬浮提示与 1-hop 标签混淆）
  const nameCount = new Map();
  for (const it of out) nameCount.set(it.name, (nameCount.get(it.name) || 0) + 1);
  for (const it of out) {
    if ((nameCount.get(it.name) || 0) > 1) {
      it.name = it.line != null ? `${it.name}:${it.line}` : `${it.name}·${it.otherId.slice(-4)}`;
      it.tipName = it.name;
    }
  }
  return out;
}

function normalizeRemoteEdge(e, idx) {
  if (!e || typeof e !== 'object') return null;
  const s = e.source || e.sourceId;
  const t = e.target || e.targetId;
  if (!s || !t) return null;
  const p = e.properties && typeof e.properties === 'object' ? e.properties : {};
  return {
    edgeIndex: -(idx + 1),
    source: String(s),
    target: String(t),
    kind: e.kind || e.relation || (e.type === 'CALLS' ? 'calls' : (e.type === 'BRIDGES' || e.type === 'CALLS_FFI') ? 'bridges' : e.type === 'IMPORTS' ? 'imports' : (e.kind || e.type || 'calls').toLowerCase()),
    confidence: typeof e.confidence === 'number' ? e.confidence : (typeof p.confidence === 'number' ? p.confidence : null),
    reason: e.reason || p.reason || '',
    bridgeKind: e.bridgeKind || p.bridgeKind || '',
    sourceLanguage: e.sourceLanguage || p.sourceLanguage || '',
    targetLanguage: e.targetLanguage || p.targetLanguage || '',
    externalName: e.externalName || p.externalName || ''
  };
}

/** 将服务端 /neighbors 返回的真实节点档案注册进 nodesById（仅服务端真实返回的节点，绝不凭空造符号） */
export function ensureRemoteNodeRegistered(model, rawNode, fallbackId) {
  const id = String((rawNode && rawNode.id) || fallbackId || '');
  if (!id) return null;
  const existing = model.nodesById.get(id);
  if (existing) return existing;
  if (!rawNode || typeof rawNode !== 'object') return null;
  const kind = rawNode.kind === 'file' || rawNode.kind === 'sourceFile' ? 'file' : (rawNode.kind === 'risk' ? 'risk' : 'symbol');
  const label = String(rawNode.label || rawNode.name || id);
  const name = kind === 'file' ? basename(label) : cleanGraphLabel(label, id, kind, rawNode.file || '');
  const file = typeof rawNode.file === 'string' ? rawNode.file : '';
  const line = typeof rawNode.line === 'number' && rawNode.line > 0 ? rawNode.line : null;
  const rec = {
    id, kind, symKind: '', kindLabel: kind === 'file' ? '文件' : (kind === 'risk' ? '风险点' : '符号'),
    label, name, fullLabel: label, file, line, endLine: null, modulePath: '',
    visibility: '', exported: false,
    language: rawNode.language || rawNode.lang || fileExtLang(file) || (model.meta.language && model.meta.language !== 'auto' ? model.meta.language : ''),
    isExternal: !file, isTest: isTestPath(file), isFfi: rawNode.ffi === true || isFfiNode(file, name, ''),
    inGraph: true, inDegree: 1, outDegree: 1, callIn: 0, callOut: 0, effDegree: 1,
    fanIn: null, fanOut: null, hotspotRank: -1, isHotspot: false, entryPoint: false,
    depWeight: typeof rawNode.depWeight === 'number' ? rawNode.depWeight : 0,
    directDependents: Number(rawNode.directDependents) || 0,
    transitiveDependents: Number(rawNode.transitiveDependents) || 0
  };
  const b = deriveRawBucket(rec, { modules: [], multiLang: (model.meta.languages || []).length > 1 });
  rec.bucketKey = b.key; rec.bucketLabel = b.label; rec.origBucketKey = b.key; rec.origBucketLabel = b.label; rec.moduleKey = b.key;
  let bi = null;
  const sec = model.sectors.find(s => s.key === b.key || (file && s.key && file.startsWith(s.key + '/')))
    || model.sectors.find(s => s.key === '__other_modules__')
    || model.sectors[0];
  bi = sec ? sec.index : 0;
  rec.sectorIndex = bi;
  rec.sectorId = model.sectors[bi] ? model.sectors[bi].id : '';
  rec.sectorLabel = model.sectors[bi] ? model.sectors[bi].label : b.label;
  model.nodesById.set(id, rec);
  return rec;
}

/**
 * 将服务端 /neighbors 返回的 1-hop 节点与边注入内存图模型：
 * 当用户从全仓 /search 命中一颗原本不在 3,200 主图里的符号时，通过此函数补齐它的真实 1-hop 调用关系，
 * 使星环 1-hop 光束、调用流向视图与右侧详情面板都能完整点亮。
 */
export function hydrateRemoteHop1(model, focalId, remoteData) {
  if (!model || !focalId || !remoteData || typeof remoteData !== 'object') return 0;
  const hop1 = remoteData.hop1;
  if (!hop1 || typeof hop1 !== 'object') return 0;
  const h1Nodes = Array.isArray(hop1.nodes) ? hop1.nodes : [];
  const h1Edges = Array.isArray(hop1.edges) ? hop1.edges : [];
  for (const n of h1Nodes) ensureRemoteNodeRegistered(model, n, n && n.id);

  let added = 0;
  const existingKeys = new Set();
  for (const e of (model.inEdges.get(focalId) || [])) {
    existingKeys.add(`${e.source}|${e.target}|${e.kind}`);
  }
  for (const e of (model.outEdges.get(focalId) || [])) {
    existingKeys.add(`${e.source}|${e.target}|${e.kind}`);
  }

  let seq = (model.edges ? model.edges.length : 0) + 100000;
  for (const rawE of h1Edges) {
    const e = normalizeRemoteEdge(rawE, seq++);
    if (!e || e.source === e.target) continue;
    if (e.source !== focalId && e.target !== focalId) continue;
    const k = `${e.source}|${e.target}|${e.kind}`;
    if (existingKeys.has(k)) continue;
    if (!model.nodesById.has(e.source) || !model.nodesById.has(e.target)) continue;
    existingKeys.add(k);
    if (!model.outEdges.has(e.source)) model.outEdges.set(e.source, []);
    if (!model.inEdges.has(e.target)) model.inEdges.set(e.target, []);
    model.outEdges.get(e.source).push(e);
    model.inEdges.get(e.target).push(e);
    if (Array.isArray(model.edges)) model.edges.push(e);
    added++;
  }
  return added;
}

/**
 * 可选合并服务端 GET /api/snapshot/<id>/neighbors 返回的真实邻居/边到当前 analysis 的 2-hop 波及：
 * - 原生兼容 Track 1 结构 { hop1: { nodes, edges }, hop2: { nodes, edges } }（hop2.edges 连接 hop2 节点与 1-hop 桥接节点）；
 * - 也兼容常见 neighbors / items / nodes / edges / indirect 数组形式；
 * - 严格排除焦点与 1-hop 邻居，最多 36 条 filament；绝不编造桥接边或符号。
 */
export function mergeRemoteHop2(analysis, model, remoteData, dcState = null, checkedMap = {}) {
  if (!analysis || !model || remoteData == null) return 0;
  const focal = analysis.focal;
  const ctxInfo = dcState ? { risk: dcState.risk } : null;
  const oneHopIds = new Set(analysis.allItems.map(i => i.otherId));
  const oneHopById = new Map(analysis.allItems.map(i => [i.otherId, i]));
  const baseOccupied = new Set([focal.id, ...oneHopIds]);
  const candMap = new Map(); // id -> { id, viaId, edge, score }
  let edgeSeq = 0;

  const isOccupied = (id) => baseOccupied.has(id)
    || (analysis.hop2Items && analysis.hop2Items.some(it => it.otherId === id))
    || candMap.has(id);

  const addCand = (id, viaId, edge, allowedBridges = oneHopIds) => {
    id = String(id); viaId = String(viaId);
    if (!id || isOccupied(id) || id === focal.id) return;
    if (!viaId || (!allowedBridges.has(viaId) && viaId !== focal.id)) return;
    const score = (edge.kind === 'calls' ? 60 : 35) + (edge.confidence != null ? Math.round(edge.confidence * 30) : 20)
      + ((model.nodesById.get(id)?.moduleKey || '') !== focal.moduleKey ? 40 : 0);
    candMap.set(id, { id, viaId, edge, score });
  };

  // 1) Track 1 原生结构：hop1.nodes / hop1.edges + hop2.nodes / hop2.edges
  if (remoteData && typeof remoteData === 'object' && (remoteData.hop2 || remoteData.hop1)) {
    const hop1Obj = remoteData.hop1 || {};
    const hop2Obj = remoteData.hop2 || {};
    const h1Nodes = Array.isArray(hop1Obj.nodes) ? hop1Obj.nodes : [];
    const h2Nodes = Array.isArray(hop2Obj.nodes) ? hop2Obj.nodes : [];
    const h1Edges = Array.isArray(hop1Obj.edges) ? hop1Obj.edges : [];
    const h2Edges = Array.isArray(hop2Obj.edges) ? hop2Obj.edges : [];

    const h1NodeIds = new Set();
    for (const n of h1Nodes) {
      const rec = ensureRemoteNodeRegistered(model, n, n && n.id);
      if (rec) h1NodeIds.add(rec.id);
    }
    // 远端提供的 1-hop 节点补入 oneHopIds 判定集（仅用于识别桥接，不改本地 1-hop 列表与统计）
    const bridgeIds = new Set(oneHopIds);
    for (const id of h1NodeIds) bridgeIds.add(id);
    for (const e of h1Edges) {
      const s = e && (e.source || e.sourceId), t = e && (e.target || e.targetId);
      if (s && String(s) !== focal.id) bridgeIds.add(String(s));
      if (t && String(t) !== focal.id) bridgeIds.add(String(t));
    }

    // 先把 hop2.nodes 档案准备好，供候选创建时取用
    const h2RecById = new Map();
    for (const n of h2Nodes) {
      const rec = ensureRemoteNodeRegistered(model, n, n && n.id);
      if (rec) h2RecById.set(rec.id, rec);
    }

    // hop2.edges 的一端是 1-hop 桥接（bridgeIds），另一端是 2-hop 目标
    for (const rawE of h2Edges) {
      const e = normalizeRemoteEdge(rawE, edgeSeq++);
      if (!e) continue;
      const sIsBridge = bridgeIds.has(e.source) && e.source !== focal.id;
      const tIsBridge = bridgeIds.has(e.target) && e.target !== focal.id;
      if (sIsBridge && !tIsBridge) {
        ensureRemoteNodeRegistered(model, h2RecById.get(e.target) || null, e.target);
        if (model.nodesById.has(e.target)) addCand(e.target, e.source, e, bridgeIds);
      } else if (tIsBridge && !sIsBridge) {
        ensureRemoteNodeRegistered(model, h2RecById.get(e.source) || null, e.source);
        if (model.nodesById.has(e.source)) addCand(e.source, e.target, e, bridgeIds);
      } else if (h2RecById.has(e.target) && bridgeIds.has(e.source)) {
        addCand(e.target, e.source, e, bridgeIds);
      } else if (h2RecById.has(e.source) && bridgeIds.has(e.target)) {
        addCand(e.source, e.target, e, bridgeIds);
      }
    }

    // 对 hop2.nodes 中没有直接出现在 hop2.edges 的节点，若其与某个已知 1-hop 桥接有真实边（本地或 hop1Edges）则连上
    for (const [id] of h2RecById) {
      if (isOccupied(id) || !model.nodesById.has(id)) continue;
      for (const le of (model.inEdges.get(id) || [])) {
        if (RELATION_KINDS.has(le.kind) && bridgeIds.has(le.source)) { addCand(id, le.source, le, bridgeIds); break; }
      }
      if (!isOccupied(id)) {
        for (const le of (model.outEdges.get(id) || [])) {
          if (RELATION_KINDS.has(le.kind) && bridgeIds.has(le.target)) { addCand(id, le.target, le, bridgeIds); break; }
        }
      }
    }
  } else {
    // 2) 通用回退结构（数组 / neighbors / items / nodes / edges）
    const rawEdges = Array.isArray(remoteData)
      ? remoteData.filter(x => x && typeof x === 'object' && (x.source || x.sourceId) && (x.target || x.targetId))
      : (Array.isArray(remoteData.edges) ? remoteData.edges : (Array.isArray(remoteData.links) ? remoteData.links : []));
    rawEdges.forEach((re) => {
      const e = normalizeRemoteEdge(re, edgeSeq++);
      if (!e) return;
      if (oneHopIds.has(e.source) && !isOccupied(e.target)) addCand(e.target, e.source, e);
      else if (oneHopIds.has(e.target) && !isOccupied(e.source)) addCand(e.source, e.target, e);
    });

    const listFields = ['neighbors', 'items', 'nodes', 'results', 'indirect', 'hop2Neighbors'];
    const rawItems = Array.isArray(remoteData)
      ? remoteData.filter(x => typeof x === 'string' || (x && typeof x === 'object' && !(x.source || x.sourceId)))
      : listFields.flatMap(k => Array.isArray(remoteData[k]) ? remoteData[k] : []);

    rawItems.forEach((entry) => {
      const obj = typeof entry === 'string' ? { id: entry } : entry;
      if (!obj || typeof obj !== 'object') return;
      const rawId = obj.id || obj.nodeId || obj.targetId || obj.target || obj.otherId;
      if (!rawId || isOccupied(String(rawId))) return;
      const idStr = String(rawId);
      if (!model.nodesById.has(idStr)) ensureRemoteNodeRegistered(model, obj, idStr);
      if (!model.nodesById.has(idStr)) return;
      let viaId = obj.viaId || obj.via || obj.bridgeId || obj.parentId || obj.fromId || null;
      if (viaId != null && !oneHopIds.has(String(viaId))) viaId = null;
      let realEdge = null;
      if (!viaId) {
        for (const e of (model.inEdges.get(idStr) || [])) {
          if (RELATION_KINDS.has(e.kind) && oneHopIds.has(e.source)) { viaId = e.source; realEdge = e; break; }
        }
        if (!viaId) {
          for (const e of (model.outEdges.get(idStr) || [])) {
            if (RELATION_KINDS.has(e.kind) && oneHopIds.has(e.target)) { viaId = e.target; realEdge = e; break; }
          }
        }
      }
      if (viaId) addCand(idStr, String(viaId), realEdge || obj);
    });
  }

  if (!candMap.size) return 0;
  const room = Math.max(0, MAX_HOP2_CHORDS - (analysis.hop2Items || []).length);
  if (room <= 0) return 0;

  const ranked = [...candMap.values()].sort((a, b) => b.score - a.score || a.id.localeCompare(b.id)).slice(0, room);
  const added = [];
  for (const c of ranked) {
    const viaNodeItem = oneHopById.get(c.viaId);
    const viaNameRaw = (viaNodeItem && viaNodeItem.name) || (model.nodesById.get(c.viaId)?.name) || c.viaId;
    const viaShort = viaNameRaw.length > 18 ? viaNameRaw.slice(0, 17) + '…' : viaNameRaw;
    const item = buildRelationItem(model, focal, c.edge, c.edge.source === c.viaId ? 'out' : 'in', ctxInfo, dcState, checkedMap, {
      key: `hop2:${c.viaId}:${c.id}`,
      otherId: c.id,
      hop: 2,
      viaId: c.viaId,
      viaName: viaNameRaw,
      chordPriority: c.score
    });
    if (!item) continue;
    item.reasonZh = `经 ${viaShort} 二跳波及 · ${item.reasonZh}`;
    item.tipKind = `2 跳间接波及 · 经 ${viaShort}`;
    added.push(item);
  }

  analysis.hop2Items = [...(analysis.hop2Items || []), ...added];
  analysis.hop2Chords = analysis.hop2Items.map(it => toChord(it, 2));
  analysis.hop2Count = analysis.hop2Items.length;
  analysis.metrics.hop2Count = analysis.hop2Items.length;
  return added.length;
}

/**
 * 生成当前焦点符号的完整真实上下游分析：
 * - 符号：严格取 target === id / source === id 的真实 graph 边（calls / imports / related）；
 * - 文件节点：包含 defines / owns 等真实结构边；对不在 graph 中的源文件路径，基于该文件真实包含符号的外部连接边汇总。
 */
export function getSymbolAnalysis(model, targetRef, dcState = null, checkedMap = {}) {
  let focal = typeof targetRef === 'string' ? model.nodesById.get(targetRef) : null;
  let virtualFile = null;

  if (!focal && targetRef && typeof targetRef === 'object') {
    if (targetRef.kind === 'file' && targetRef.file) {
      const fid = targetRef.id || `file:${targetRef.file}`;
      focal = model.nodesById.get(targetRef.id || '') || model.nodesById.get(`file:${targetRef.file}`) || null;
      if (!focal) {
        virtualFile = targetRef.file;
        const sample = model.sectors[0] || { index: 0, label: '' };
        focal = {
          id: fid,
          kind: 'file',
          symKind: 'file',
          kindLabel: '源文件',
          label: targetRef.file,
          name: basename(targetRef.file),
          fullLabel: targetRef.file,
          file: targetRef.file,
          line: null,
          endLine: null,
          modulePath: '',
          visibility: '',
          language: fileExtLang(targetRef.file) || model.meta.language,
          isExternal: false,
          isTest: isTestPath(targetRef.file),
          isFfi: isFfiNode(targetRef.file, targetRef.file, ''),
          inGraph: false,
          inDegree: 0,
          outDegree: 0,
          callIn: 0,
          callOut: 0,
          sectorIndex: sample.index,
          sectorLabel: sample.label,
          sectorId: sample.id || '',
          moduleKey: `file:${targetRef.file}`,
          isVirtualFile: true
        };
        // 归入对应目录扇区（若存在同名桶）
        const base = deriveRawBucket(focal, { modules: [], multiLang: model.meta.languages.length > 1 });
        const secHit = model.sectors.find(s => s.key === base.key);
        if (secHit) {
          focal.sectorIndex = secHit.index;
          focal.sectorLabel = secHit.label;
          focal.sectorId = secHit.id;
        }
      }
    }
  }

  if (!focal) return null;

  const ctxInfo = dcState ? { risk: dcState.risk } : null;
  const inItems = [];
  const outItems = [];
  const seenEdgeIdx = new Set();

  const buildItem = (edge, direction) => {
    if (edge.source === edge.target) return; // 自环不重复计入上下游影响（避免同一节点同时出现在左右两列）
    const item = buildRelationItem(model, focal, edge, direction, ctxInfo, dcState, checkedMap);
    if (!item) return;
    (direction === 'in' ? inItems : outItems).push(item);
  };

  if (virtualFile) {
    // 虚拟文件视图：只统计真实包含在该文件内的符号与外部符号之间的真实 graph 边
    const memberIds = new Set();
    for (const n of model.nodesById.values()) {
      if (n.kind === 'symbol' && n.file === virtualFile) memberIds.add(n.id);
    }
    for (const mid of memberIds) {
      for (const e of (model.inEdges.get(mid) || [])) {
        if (memberIds.has(e.source) || !RELATION_KINDS.has(e.kind)) continue;
        const ek = `in:${e.edgeIndex}:${e.source}`;
        if (seenEdgeIdx.has(ek)) continue;
        seenEdgeIdx.add(ek);
        buildItem(e, 'in');
      }
      for (const e of (model.outEdges.get(mid) || [])) {
        if (memberIds.has(e.target) || !RELATION_KINDS.has(e.kind)) continue;
        const ek = `out:${e.edgeIndex}:${e.target}`;
        if (seenEdgeIdx.has(ek)) continue;
        seenEdgeIdx.add(ek);
        buildItem(e, 'out');
      }
    }
    focal.memberCount = memberIds.size;
  } else {
    const allowedKinds = (focal.kind === 'symbol' || focal.kind === 'risk') ? RELATION_KINDS : STRUCTURAL_KINDS;
    for (const e of (model.inEdges.get(focal.id) || [])) {
      if (allowedKinds.has(e.kind)) buildItem(e, 'in');
    }
    for (const e of (model.outEdges.get(focal.id) || [])) {
      if (allowedKinds.has(e.kind)) buildItem(e, 'out');
    }
  }

  const sortItems = (arr) => arr.sort((a, b) => b.chordPriority - a.chordPriority || a.name.localeCompare(b.name) || a.key.localeCompare(b.key));
  sortItems(inItems);
  sortItems(outItems);

  // 同名目标消歧：例如 std 的 BTreeMap::new 与 BTreeSet::new 的 label 都是 new，直接用真实 id 的父级路径段或真实行号区分
  const nameGroups = new Map();
  for (const it of [...inItems, ...outItems]) {
    if (!nameGroups.has(it.name)) nameGroups.set(it.name, []);
    nameGroups.get(it.name).push(it);
  }
  for (const group of nameGroups.values()) {
    if (group.length < 2) continue;
    for (const it of group) {
      const other = model.nodesById.get(it.otherId);
      const rawId = String((other && other.id) || '').replace(/^\S*?symbol:/, '').replace(/^symbol:/, '');
      const segs = rawId.split('::').filter(Boolean);
      let disp = '';
      if (segs.length >= 2) {
        const parent = segs[segs.length - 2];
        if (parent && parent !== 'crate' && parent !== it.name) disp = `${parent}::${it.name}`;
      }
      if (disp) it.name = disp;
      it.dedupKey = `${it.name}|${it.fileLine}|${it.edgeKind}`;
    }
    // 若仍重名（如同一路径不同实现行），附真实行号或真实文件 basename 区分
    const byDisp = new Map();
    for (const it of group) {
      const k = it.name;
      if (!byDisp.has(k)) byDisp.set(k, []);
      byDisp.get(k).push(it);
    }
    for (const sub of byDisp.values()) {
      if (sub.length < 2) continue;
      for (const it of sub) {
        if (it.line != null) it.name = `${it.name}:${it.line}`;
        else it.name = `${it.name}#${it.edgeIndex}`;
      }
    }
  }

  const allItems = [...inItems, ...outItems];
  const candAll = allItems.filter(i => i.category === 'candidate');
  const reviewItems = candAll.slice().sort((a, b) => b.chordPriority - a.chordPriority);
  const pendingItems = reviewItems.filter(i => !i.reviewed);

  // 4 个真实统计数字（全部直接由真实边条目计算，无硬编码默认值）
  // 波及文件：焦点自身与直接上下游节点所涉及的真实源文件去重数（外部无路径的 std 符号不计入文件）
  const filesInvolved = new Set();
  if (focal.file) filesInvolved.add(focal.file);
  for (const it of allItems) {
    if (it.file) filesInvolved.add(it.file);
  }
  const testIds = new Set();
  for (const it of allItems) if (it.isTest) testIds.add(it.otherId);
  const confirmedItems = allItems.filter(i => i.category === 'confirmed');
  const boundaryItems = allItems.filter(i => i.category === 'boundary');
  const boundaryNonTest = boundaryItems.filter(i => !i.isTest).length;

  // 热点/风险徽标：仅依据真实信号
  const symDc = dcState && focal.kind === 'symbol' ? dcState.getSymbolChangeInfo(focal) : null;
  const focalChanged = dcState ? dcState.isNodeChanged(focal) : false;
  let badge = null;
  if (focal.kind === 'risk') {
    badge = { text: '风险诊断', cls: 'risk-red', level: 'high' };
  } else if (symDc && symDc.risk) {
    const rl = symDc.risk;
    badge = {
      text: `Git ${RISK_LABELS[rl] || symDc.risk.toUpperCase()}`,
      cls: (rl === 'high' || rl === 'critical') ? 'risk-red' : (rl === 'medium' ? 'risk-amber' : 'risk-green'),
      level: (rl === 'high' || rl === 'critical') ? 'high' : (rl === 'medium' ? 'mid' : 'low')
    };
  } else if (focalChanged && (dcState.risk === 'high' || dcState.risk === 'critical')) {
    badge = { text: 'Git 改动', cls: 'risk-red', level: 'high' };
  } else if (focalChanged) {
    badge = { text: 'Git 改动', cls: 'risk-amber', level: 'mid' };
  } else if (pendingItems.length > 0) {
    badge = { text: `待核对 ${pendingItems.length}`, cls: 'risk-amber', level: 'mid' };
  } else if (focal.isHotspot || focal.hotspotRank >= 0) {
    badge = { text: '连接热点', cls: 'risk-blue', level: 'low' };
  } else {
    badge = { text: '高置信', cls: 'risk-green', level: 'low' };
  }

  const metrics = {
    files: filesInvolved.size,
    confirmed: confirmedItems.length,
    review: pendingItems.length,
    reviewTotal: reviewItems.length,
    tests: testIds.size,
    inCount: inItems.length,
    outCount: outItems.length,
    boundary: boundaryItems.length,
    boundaryTest: testIds.size,
    boundaryOther: boundaryNonTest,
    hop2Count: 0
  };
  const oneLiner = computeOneLiner({ focal, metrics });

  const chords = allItems.slice()
    .sort((a, b) => b.chordPriority - a.chordPriority)
    .slice(0, MAX_CHORDS)
    .map(item => toChord(item, 1));

  const hop2Items = computeHop2Items(model, focal, chords, inItems, outItems, ctxInfo, dcState, checkedMap);
  const hop2Chords = hop2Items.map(it => toChord(it, 2));
  metrics.hop2Count = hop2Items.length;

  const sector = model.sectors[focal.sectorIndex] || model.sectors[0] || null;
  const focalCsInfo = symDc || (focalChanged && dcState && dcState.changedSymbols.length
    ? dcState.changedSymbols.find(cs => focal.file && pathMatches(focal.file, cs.file)) || null
    : null);

  return {
    focal,
    sector,
    sectorIndex: focal.sectorIndex,
    inItems,
    outItems,
    allItems,
    reviewItems,
    pendingItems,
    confirmedItems,
    boundaryItems,
    chords,
    hop2Items,
    hop2Chords,
    hop2Count: hop2Items.length,
    metrics,
    badge,
    oneLiner,
    boundaryAlert: !!(dcState && (dcState.risk === 'high' || dcState.risk === 'critical')) || focal.kind === 'risk',
    riskLevel: focal.kind === 'risk' || (focalChanged && (dcState?.risk === 'high' || dcState?.risk === 'critical'))
      ? 'high'
      : (pendingItems.length || focalChanged ? 'mid' : 'low'),
    focalChanged,
    focalChangeInfo: focalCsInfo,
    dcState
  };
}

/** 根据真实条目数量生成 ≤34 字的精炼一句中文（供初次分析与核对勾选后同步刷新） */
export function computeOneLiner(a) {
  const f = a.focal;
  const m = a.metrics;
  let oneLiner = '';
  if (f.kind === 'file' || f.kind === 'package') {
    oneLiner = `${m.inCount} 处上游关联，${m.outCount} 处内部/下游依赖。`;
  } else if (!m.inCount && !m.outCount) {
    oneLiner = f.inGraph
      ? '当前图谱中无展开的直接调用或引用边。'
      : '快照图谱未展开该符号边，已定位真实定义。';
  } else if (m.review > 0) {
    oneLiner = `${m.confirmed} 处高置信，${m.review} 处待核对，涉 ${m.files} 个文件。`;
  } else {
    oneLiner = `${m.confirmed} 处高置信调用/关联，无待核对歧义边。`;
  }
  return oneLiner.length > 34 ? oneLiner.slice(0, 33) + '…' : oneLiner;
}

export function shortRowSym(sym) {
  return String(sym || '').replace(/^symbol:/, '').replace(/^include\//, '');
}
