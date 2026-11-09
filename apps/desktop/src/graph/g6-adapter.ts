// G6GraphAdapter — 新 Workbench 的 G6 渲染适配层（P0-A Track A #2 / F1 #7）。
//
// 与旧 graph-g6.js 不同：edge 元素携带 relationKey（语义身份，不是布局 id），
// 并发出 edge click / edge hover 事件（F0 字符化确认的 legacy gap）。
// G6 只做渲染/交互；语义、高亮、选择所有权在 GraphController。
import type { GraphSelection, SnapshotEdge, SnapshotNode } from "../types";
import { relationKeyOf } from "../data/snapshot-reader";
import { computeHighlight } from "./highlight";
import type { HighlightHover } from "./highlight";

export interface G6AdapterCallbacks {
  onSelectNode(nodeId: string, additive?: boolean): void;
  onFocusNode(nodeId: string): void;
  onHoverNode(nodeId: string | null): void;
  onSelectEdge(relationKey: string, additive?: boolean): void;
  onHoverEdge(relationKey: string | null): void;
  onCanvasClick(): void;
}

export interface G6Like {
  new (config: unknown): G6GraphLike;
}
export interface G6GraphLike {
  on(event: string, fn: (evt: { target?: { id?: string }; originalEvent?: unknown; targetType?: string }) => void): void;
  render(): Promise<void> | void;
  destroy(): void;
  setElementState(states: Record<string, string[]>): void;
  emit?: (event: string, evt: unknown) => void;
  resize?: (w: number, h: number) => void;
  /** 容器尺寸变化后把图缩放到可见范围 */
  fitView?: (options?: unknown) => void;
  focusElement?: (id: string | string[], options?: unknown) => Promise<void> | void;
}

export interface RenderOptions {
  selection?: GraphSelection;
  hover?: HighlightHover;
  focusNodeId?: string;
  /** 沉浸态：内容要给浮在画布上的顶栏/状态栏让位 */
  immersive?: boolean;
  onRenderError?(err: Error): void;
}

/**
 * G6 边元素 id —— 唯一实例身份，与语义身份（relationKey）分离（§6.1）。
 *
 * - occurrenceKey 存在时：直接用 occurrenceKey（事实层提供的稳定调用位置身份）；
 * - 否则 relation-level：`<relationKey>#<全局序号>`。序号仅保证 G6 元素 id 唯一，
 *   是布局实例身份，明确不做跨版本稳定承诺（与 §6.1「排序序号不能宣称稳定身份」一致）。
 */

/**
 * 网格布局（符号级专用）。
 *
 * 为什么不放任力导向：60+ 符号自由散开会互相压、整体漂移，每次重挂位置还都变。
 * 这里按画布宽高比反算行列数，保证所有节点落在一屏内，绝不溢出。
 * 文件分组靠颜色表达；节点按 file 排序，同文件的自然相邻。
 */
function gridLayout(
  nodes: SnapshotNode[],
  width: number,
  height: number,
  padTop = 46,
  padBottom = 46,
): Map<string, { x: number; y: number }> {
  const PAD = 46;
  const n = Math.max(nodes.length, 1);
  const innerW = Math.max(width - PAD * 2, 120);
  const innerH = Math.max(height - padTop - padBottom, 90);
  const aspect = innerW / innerH;
  const cols = Math.max(1, Math.min(n, Math.round(Math.sqrt(n * aspect))));
  const rows = Math.max(1, Math.ceil(n / cols));
  // 格子有上限：15 个节点摊满 1440px 就是一盘散沙，聚在中间反而像结构
  const cellW = Math.min(innerW / cols, 176);
  const cellH = Math.min(innerH / rows, 132);
  const gridW = cols * cellW;
  const gridH = rows * cellH;
  const offsetX = PAD + Math.max(0, (innerW - gridW) / 2);
  const offsetY = padTop + Math.max(0, (innerH - gridH) / 2);

  const sorted = [...nodes].sort((a, b) => (a.file ?? "").localeCompare(b.file ?? ""));
  const out = new Map<string, { x: number; y: number }>();
  sorted.forEach((node, i) => {
    const c = i % cols;
    const r = Math.floor(i / cols);
    out.set(node.id, {
      x: offsetX + (c + 0.5) * cellW,
      y: offsetY + (r + 0.5) * cellH,
    });
  });
  return out;
}

/** 标签只取末段，超过 10 字符截断——图上的字是导航用的，不是完整路径。 */
function shortLabel(label: string): string {
  const base = label.split(/[\\/]/).filter(Boolean).pop() ?? label;
  return base.length > 15 ? `${base.slice(0, 14)}…` : base;
}

export function edgeElementId(e: SnapshotEdge, index: number): string {
  if (e.occurrenceKey) return e.occurrenceKey;
  return `${relationKeyOf(e)}#${index}`;
}

/** 轻量依赖注入：测试传 fake，生产传 @antv/g6。 */
export class G6GraphAdapter {
  private graph: G6GraphLike | null = null;
  private lastImmersive = false;
  private lastNodes: SnapshotNode[] = [];
  private lastEdges: SnapshotEdge[] = [];
  private lastSelection: GraphSelection = { type: "none" };
  private lastHover: HighlightHover = null;
  private lastTopology = "";
  private edgeElementToRelation = new Map<string, string>();
  public lastError: string | null = null;

  constructor(
    private readonly callbacks: G6AdapterCallbacks,
    private readonly g6Factory: G6Like,
    private readonly container: HTMLElement,
  ) {}

  render(nodes: SnapshotNode[], edges: SnapshotEdge[], opts: RenderOptions = {}): boolean {
    this.lastNodes = nodes;
    this.lastEdges = edges;
    this.lastSelection = opts.selection ?? this.lastSelection;
    this.lastImmersive = opts.immersive ?? this.lastImmersive;
    if (opts.hover !== undefined) this.lastHover = opts.hover;
    const topology = topologyKey(nodes, edges);
    if (this.graph && topology === this.lastTopology) {
      this.applyHighlight(this.graph);
      return true;
    }
    // destroy 会清空 lastTopology；新拓扑写入必须放在 destroy 之后，
    // 否则紧接着的 setSelection 会误判拓扑变化并重挂力导向。
    this.destroy();
    this.lastTopology = topology;
    const width = Math.max(600, this.container.clientWidth || 800);
    const height = Math.max(400, this.container.clientHeight || 600);
    const hl = computeHighlight(nodes, edges, this.lastSelection, this.lastHover);

    this.edgeElementToRelation.clear();
    const visibleEdges = edges.filter((e) => e.kind !== "defines" && e.kind !== "owns");
    const g6Edges = visibleEdges.map((e, i) => {
      const key = relationKeyOf(e);
      const elemId = edgeElementId(e, i); // 唯一元素 id；平行边各自独立渲染
      this.edgeElementToRelation.set(elemId, key);
      return {
        id: elemId,
        source: e.source,
        target: e.target,
        data: { raw: e, kind: e.kind, relationKey: key },
        style: edgeStyle(e, key, hl),
      };
    });

    const FILE_HUES = ["#0f766e", "#b45309", "#7e22ce", "#0369a1", "#9a3412", "#4d7c0f", "#a21caf", "#334155"];
    const hueOf = (file: string | undefined) => {
      if (!file) return "#8c8779";
      let h = 0;
      for (let i = 0; i < file.length; i += 1) h = (h * 31 + file.charCodeAt(i)) | 0;
      return FILE_HUES[Math.abs(h) % FILE_HUES.length];
    };

    // canvas 不认 CSS 变量，主题色必须在渲染时读出来
    const dark = typeof document !== "undefined" && document.documentElement.dataset.theme === "dark";
    const INK = dark ? "#eceadf" : "#1b1a16";
    const LABEL_BG = dark ? "#1b1a17" : "#ffffff";

    const grid = edges.length >= 20
      // 按画布高度取比例，不写死像素：窗口大小、缩放、容器算法变了都不会压到内容
      ? gridLayout(
          nodes, width, height,
          this.lastImmersive ? Math.round(height * 0.075) : 46,
          this.lastImmersive ? Math.round(height * 0.055) : 30,
        )
      : null;
    // 一格能分到多少面积，决定点画多大。固定 12px 在沉浸态的大画布上像撒芝麻。
    const density = Math.sqrt((width * height) / Math.max(nodes.length, 1));
    const dotSize = Math.round(Math.max(9, Math.min(19, density * 0.17)));
    const g6Nodes = nodes.map((n) => {
      const isSel = hl.selected.has(n.id);
      const isNb = hl.neighbor.has(n.id);
      const pos = grid?.get(n.id);
      return {
        id: n.id,
        data: { raw: n, kind: n.kind, selected: isSel, neighbor: isNb },
        style: {
          ...(pos ? { x: pos.x, y: pos.y } : {}),
          size: isSel ? dotSize + 8 : isNb ? dotSize + 3 : dotSize,
          fill: isSel ? "#c2410c" : hueOf(n.kind === "file" ? n.label : n.file),
          opacity: hl.dimmed.has(n.id) ? 0.2 : 1,
          // 语言身份角标：快照节点自述，缺席即未知（不渲染角标），前端不重算
          ...(n.language && !dark && (n.kind === "file" || n.kind === "package")
            ? {
                badges: [
                  {
                    text: n.language,
                    placement: "right-top",
                    fontSize: 9,
                    padding: [1, 4, 1, 4],
                    backgroundFill: "#f0ece2",
                    fill: "#57544a",
                  },
                ],
              }
            : {}),
          // 标签只取末段。网格布局每个节点占一格，标出来不会互相压；
          // 力导向那套（小图）仍然只标文件级，否则必然糊成一片。
          // 暗色也画标签：底色已经靠 labelBackground 关掉了，不存在白条问题，
          // 不画的话暗色图就只剩一堆没有名字的点。
          labelText: shortLabel(n.label),
          labelFill: INK,
          labelFontSize: 10,
          labelPlacement: "right",
          labelOffsetX: 7,
          labelOffsetY: 0,
          labelBackground: !dark && !grid,
          labelBackgroundFill: LABEL_BG,
          labelBackgroundOpacity: 0.9,
          labelBackgroundPadding: [1, 3, 1, 3],
        },
      };
    });

    try {
      const graph = new this.g6Factory({
        container: this.container,
        width,
        height,
        autoResize: true,
        // 网格坐标已经铺满容器，G6 再 autoFit 一次就是重复缩放：
        // 结果是节点变小、颜色发虚，整张图变成水印。
        autoFit: grid ? false : "view",
        padding: grid ? 0 : 40,
        zoomRange: [0.08, 4],
        // 入场动画会让节点从透明淡入。代码图不需要，而且切布局重挂每次都要重播
        // 一遍，截到的永远是中间帧，看着像"图没渲染出来"。
        animation: false,
        // 源数据不携带布局坐标；显式 force + collision，避免所有节点落在原点。
        // nodeSize 同时覆盖标签附近的呼吸空间，不能靠隐藏标签掩盖重叠。
        layout: grid ? undefined : {
          type: "d3-force",
          preventOverlap: true,
          nodeSize: 54,
          nodeSpacing: 14,
          linkDistance: 78,
          nodeStrength: -190,
          collideStrength: 1,
          collideIterations: 8,
          iterations: 220,
          animation: false,
        },
        data: { nodes: g6Nodes, edges: g6Edges },
        node: {
          state: {
            selected: { size: 22, fill: "#c2410c", opacity: 1 },
            neighbor: { size: 16, opacity: 0.96 },
            hovered: { size: 18, fill: "#f2762e", opacity: 1 },
            dimmed: { opacity: 0.16 },
          },
        },
        edge: {
          state: {
            selected: { lineWidth: 3.2, stroke: "#c2410c", opacity: 0.96 },
            hovered: { lineWidth: 2.6, stroke: "#f2762e", opacity: 0.9 },
            dimmed: { opacity: 0.08 },
          },
        },
        behaviors: ["drag-canvas", "zoom-canvas", "drag-element"],
      });
      graph.on("node:click", (evt) => {
        const id = evt.target?.id;
        if (id) this.callbacks.onSelectNode(id, clickIsAdditive(evt));
      });
      graph.on("node:dblclick", (evt) => {
        const id = evt.target?.id;
        if (id) this.callbacks.onFocusNode(id);
      });
      graph.on("node:pointerenter", (evt) => {
        const id = evt.target?.id;
        if (id) this.callbacks.onHoverNode(id);
      });
      graph.on("node:pointerleave", () => this.callbacks.onHoverNode(null));
      graph.on("edge:click", (evt) => {
        const key = evt.target?.id ? this.edgeElementToRelation.get(evt.target.id) : undefined;
        if (key) this.callbacks.onSelectEdge(key, clickIsAdditive(evt));
      });
      graph.on("edge:pointerenter", (evt) => {
        const key = evt.target?.id ? this.edgeElementToRelation.get(evt.target.id) : undefined;
        if (key) this.callbacks.onHoverEdge(key);
      });
      graph.on("edge:pointerleave", () => this.callbacks.onHoverEdge(null));
      graph.on("canvas:click", (evt) => {
        const targetType = (evt as { targetType?: string }).targetType;
        // 部分 G6 版本点中边/节点仍会再发 canvas:click，不能把多选清掉
        if (targetType === "node" || targetType === "edge") return;
        this.callbacks.onCanvasClick();
      });
      const result = graph.render();
      if (result && typeof result.then === "function") {
        // force 布局是异步算的；render() 返回时节点可能还在视野外，补一次 fit
        result
          .then(() => {
            // 网格坐标本身就是按容器算满的，再 fitView 会把它整体缩小一遍，
            // 结果就是节点变小、颜色发虚 —— 分栏态看着正常，沉浸态一眼能看出不对。
            if (grid) return;
            const g = graph as { fitView?: (o?: unknown) => void };
            g.fitView?.();
            // force 布局可能还有一轮微调，收尾再 fit 一次
            setTimeout(() => g.fitView?.(), 300);
          })
          .catch((err: unknown) => this.fail(err));
      }
      this.graph = graph;
      return true;
    } catch (err) {
      this.fail(err as Error);
      return false;
    }
  }

  private fail(err: unknown) {
    this.lastError = String((err as { message?: string })?.message ?? err);
    console.error("[g6-adapter] render failed", this.lastError);
  }

  setSelection(selection: GraphSelection): void {
    this.lastSelection = selection;
    this.render(this.lastNodes, this.lastEdges, { selection });
    this.frameSelection(selection);
  }

  setHover(hover: HighlightHover): void {
    this.lastHover = hover;
    if (this.graph) this.applyHighlight(this.graph);
  }

  private applyHighlight(graph: G6GraphLike): void {
    const hl = computeHighlight(this.lastNodes, this.lastEdges, this.lastSelection, this.lastHover);
    const states: Record<string, string[]> = {};
    for (const n of this.lastNodes) {
      if (hl.selected.has(n.id)) states[n.id] = ["selected"];
      else if (hl.hovered.has(n.id)) states[n.id] = ["hovered"];
      else if (hl.neighbor.has(n.id)) states[n.id] = ["neighbor"];
      else if (hl.dimmed.has(n.id)) states[n.id] = ["dimmed"];
      else states[n.id] = [];
    }
    for (const [elemId, key] of this.edgeElementToRelation) {
      if (hl.selected.has(key)) states[elemId] = ["selected"];
      else if (hl.hovered.has(key)) states[elemId] = ["hovered"];
      else if (hl.dimmed.has(key)) states[elemId] = ["dimmed"];
      else states[elemId] = [];
    }
    graph.setElementState(states);
  }

  /** 把镜头拉到选中的节点或边两端，模型看不到图，但人眼要对准当前线。 */
  private frameSelection(selection: GraphSelection): void {
    const graph = this.graph;
    if (!graph?.focusElement) return;
    const ids = frameIds(selection, this.lastEdges);
    if (ids.length === 0) return;
    try {
      void graph.focusElement(ids.length === 1 ? ids[0] : ids, { animation: true, easing: "ease-cubic" });
    } catch { /* G6 版本若无 focusElement 则保持当前视口 */ }
  }

  /** 仅供 selftest/测试注入事件用；业务代码不得依赖。 */
  getGraph(): G6GraphLike | null {
    return this.graph;
  }

  /** 已渲染边元素：relationKey → 元素 id 列表（selftest/测试注入事件用）。 */
  edgeElementIds(): Map<string, string[]> {
    const out = new Map<string, string[]>();
    for (const [elemId, key] of this.edgeElementToRelation) {
      const list = out.get(key) ?? [];
      list.push(elemId);
      out.set(key, list);
    }
    return out;
  }

  destroy(): void {
    if (this.graph) {
      try { this.graph.destroy(); } catch { /* already destroyed */ }
      this.graph = null;
    }
    this.lastTopology = "";
  }
}

function topologyKey(nodes: SnapshotNode[], edges: SnapshotEdge[]): string {
  return `${nodes.map((n) => n.id).join("\n")}\n${edges.map((e, i) => edgeElementId(e, i)).join("\n")}`;
}

function clickIsAdditive(evt: { originalEvent?: unknown }): boolean {
  const oe = evt.originalEvent as { shiftKey?: boolean; metaKey?: boolean } | undefined;
  return !!(oe && (oe.shiftKey || oe.metaKey));
}

function frameIds(selection: GraphSelection, edges: SnapshotEdge[]): string[] {
  if (selection.type === "node") return [selection.nodeId];
  if (selection.type === "relation") {
    const e = edges.find((x) => relationKeyOf(x) === selection.relationKey);
    return e ? [e.source, e.target] : [];
  }
  if (selection.type === "multi") {
    const ids = [...selection.nodeIds];
    for (const key of selection.relationKeys) {
      const e = edges.find((x) => relationKeyOf(x) === key);
      if (e) ids.push(e.source, e.target);
    }
    return [...new Set(ids)];
  }
  return [];
}

function isWeakEdge(e: SnapshotEdge): boolean {
  return typeof e.confidence === "number" && e.confidence < 0.7;
}

function edgeStyle(e: SnapshotEdge, key: string, hl: ReturnType<typeof computeHighlight>) {
  const selected = hl.selected.has(key);
  const dimmed = hl.dimmed.has(key);
  return {
    stroke: selected ? "#c2410c" : e.kind === "calls" ? "#c2410c" : "#b3ae9f",
    lineWidth: selected ? 3 : e.kind === "calls" ? 1.7 : 1.2,
    opacity: selected ? 0.96 : dimmed ? 0.08 : e.kind === "calls" ? 0.62 : 0.34,
    lineDash: isWeakEdge(e) ? [6, 4] : undefined,
    cursor: "pointer",
  };
}
