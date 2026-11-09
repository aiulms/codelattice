// GalaxyPane — 星图视图：看规模、聚类、热点，不追精确连线。
//
// 与结构图的分工：
//   - 结构图回答"这条调用怎么走"（边类型、置信度、精确端点）
//   - 星图回答"这个项目长什么样"（多大、聚成几团、从哪下手）
//
// 布局不用迭代式力导向：真实项目 3000+ 节点时 O(n²) 每帧跑不动。
// 改成确定性的"文件簇 + 螺旋"，O(n) 一次算完，结果可复现。
import { useEffect, useMemo, useRef } from "react";
import type { GraphSelection, SnapshotEdge, SnapshotNode } from "../types";

const HUES = [
  "#f2762e", "#e0b34a", "#8fbf6a", "#4fb3bf", "#6d8fd6",
  "#a78bdb", "#d96f8c", "#c9c4b6", "#7fa79a", "#d98f5c",
];

function hashStr(s: string): number {
  let h = 0;
  for (let i = 0; i < s.length; i += 1) h = (h * 31 + s.charCodeAt(i)) | 0;
  return Math.abs(h);
}

function withAlpha(hex: string, a: number): string {
  const n = parseInt(hex.slice(1), 16);
  return `rgba(${(n >> 16) & 255},${(n >> 8) & 255},${n & 255},${a})`;
}

type Placed = {
  id: string;
  label: string;
  file: string;
  kind: string;
  entry: boolean;
  degree: number;
  r: number;
  color: string;
  x: number;
  y: number;
};

type Cluster = { file: string; color: string; x: number; y: number; radius: number; count: number };

type Scene = { nodes: Placed[]; edges: Array<{ a: Placed; b: Placed; call: boolean }>; clusters: Cluster[] };

const EMPTY: Scene = { nodes: [], edges: [], clusters: [] };

/**
 * 文件簇布局：
 *   1) 文件按节点数降序，用向日葵螺旋（黄金角 137.5°）铺在大圆里 —— 大文件自然靠中心
 *   2) 文件内节点绕簇心做小螺旋，簇半径 ∝ sqrt(节点数)
 * 全程 O(n)，不做物理迭代，所以换快照立刻能出图。
 */
function buildScene(nodes: SnapshotNode[], edges: SnapshotEdge[], w: number, h: number): Scene {
  if (nodes.length === 0 || w <= 0 || h <= 0) return EMPTY;

  const byFile = new Map<string, SnapshotNode[]>();
  for (const n of nodes) {
    const key = n.file || (n.kind === "package" ? "· 包" : "· 未归属");
    const list = byFile.get(key);
    if (list) list.push(n);
    else byFile.set(key, [n]);
  }

  const groups = Array.from(byFile.entries()).sort((a, b) => b[1].length - a[1].length);
  const degree = new Map<string, number>();
  for (const e of edges) {
    degree.set(e.source, (degree.get(e.source) ?? 0) + 1);
    degree.set(e.target, (degree.get(e.target) ?? 0) + 1);
  }

  const cx = w / 2;
  const cy = h / 2;
  const outer = Math.min(w, h) * 0.40;
  const golden = Math.PI * (3 - Math.sqrt(5));
  const placed: Placed[] = [];
  const clusters: Cluster[] = [];
  const byId = new Map<string, Placed>();

  groups.forEach(([file, members], gi) => {
    const color = HUES[hashStr(file) % HUES.length];
    // 向日葵布点：sqrt 让内圈密、外圈疏
    const t = groups.length === 1 ? 0 : Math.sqrt((gi + 0.5) / groups.length);
    const ang = gi * golden;
    const gx = cx + Math.cos(ang) * outer * t;
    const gy = cy + Math.sin(ang) * outer * t * 0.82;
    const gRad = Math.min(30 + Math.sqrt(members.length) * 12, 76);

    clusters.push({ file, color, x: gx, y: gy, radius: gRad, count: members.length });

    members.forEach((n, i) => {
      const deg = degree.get(n.id) ?? 0;
      const inner = members.length === 1 ? 0 : Math.sqrt(i / members.length) * gRad;
      const ia = i * golden * 2.4;
      const p: Placed = {
        id: n.id,
        label: n.label,
        file,
        kind: n.kind,
        entry: n.kind === "entry" || n.kind === "package",
        degree: deg,
        r: 2 + Math.min(deg, 12) * 0.62 + (n.kind === "file" ? 2.4 : 0) + (n.kind === "package" ? 3.4 : 0),
        color,
        x: gx + Math.cos(ia) * inner,
        y: gy + Math.sin(ia) * inner,
      };
      placed.push(p);
      byId.set(n.id, p);
    });
  });

  const sceneEdges: Scene["edges"] = [];
  for (const e of edges) {
    const a = byId.get(e.source);
    const b = byId.get(e.target);
    if (!a || !b || a === b) continue;
    if (e.kind === "defines" || e.kind === "owns") continue; // 结构边不画，只画真实关系
    sceneEdges.push({ a, b, call: e.kind === "calls" });
  }

  return { nodes: placed, edges: sceneEdges, clusters };
}

export function GalaxyPane(props: {
  nodes: SnapshotNode[];
  edges: SnapshotEdge[];
  selection: GraphSelection;
  onSelectNode(id: string): void;
}) {
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const hostRef = useRef<HTMLDivElement | null>(null);
  const hoverRef = useRef<string | null>(null);
  const sceneRef = useRef<Scene>(EMPTY);
  const sizeRef = useRef({ w: 0, h: 0 });
  const rafRef = useRef(0);

  const selectedId = props.selection.type === "node" ? props.selection.nodeId : null;
  const selectedRef = useRef<string | null>(selectedId);
  selectedRef.current = selectedId;

  // 邻接表：hover 要高亮邻居，不能在渲染循环里现算
  const adjacency = useMemo(() => {
    const map = new Map<string, Set<string>>();
    for (const e of props.edges) {
      if (!map.has(e.source)) map.set(e.source, new Set());
      if (!map.has(e.target)) map.set(e.target, new Set());
      map.get(e.source)!.add(e.target);
      map.get(e.target)!.add(e.source);
    }
    return map;
  }, [props.edges]);
  const adjacencyRef = useRef(adjacency);
  adjacencyRef.current = adjacency;

  useEffect(() => {
    const canvas = canvasRef.current;
    const host = hostRef.current;
    if (!canvas || !host) return;

    const ctx = canvas.getContext("2d");
    if (!ctx) return;

    let disposed = false;

    const draw = (time: number) => {
      if (disposed) return;
      const dpr = window.devicePixelRatio || 1;
      const w = host.clientWidth;
      const h = host.clientHeight;
      if (w === 0 || h === 0) {
        rafRef.current = requestAnimationFrame(draw);
        return;
      }
      if (sizeRef.current.w !== w || sizeRef.current.h !== h) {
        sizeRef.current = { w, h };
        canvas.width = Math.round(w * dpr);
        canvas.height = Math.round(h * dpr);
        canvas.style.width = `${w}px`;
        canvas.style.height = `${h}px`;
        sceneRef.current = buildScene(props.nodes, props.edges, w, h);
      }

      const scene = sceneRef.current;
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      ctx.clearRect(0, 0, w, h);

      const focus = hoverRef.current ?? selectedRef.current;
      const near = focus ? (adjacencyRef.current.get(focus) ?? new Set<string>()) : null;
      const dimmed = (id: string) => !!focus && id !== focus && !(near?.has(id) ?? false);

      // 簇光晕：好看的主要来源，但它表达的是真实聚类，不是装饰
      for (const c of scene.clusters) {
        if (c.count < 2) continue;
        const g = ctx.createRadialGradient(c.x, c.y, 0, c.x, c.y, c.radius * 2.1);
        g.addColorStop(0, withAlpha(c.color, focus ? 0.05 : 0.13));
        g.addColorStop(1, withAlpha(c.color, 0));
        ctx.fillStyle = g;
        ctx.beginPath();
        ctx.arc(c.x, c.y, c.radius * 2.1, 0, Math.PI * 2);
        ctx.fill();
      }

      // 边：跨文件才画，否则一片毛线
      ctx.lineCap = "round";
      for (const e of scene.edges) {
        if (e.a.file === e.b.file && !e.call) continue;
        const related = focus && (e.a.id === focus || e.b.id === focus);
        const dim = focus && !related;
        ctx.beginPath();
        ctx.moveTo(e.a.x, e.a.y);
        const mx = (e.a.x + e.b.x) / 2;
        const my = (e.a.y + e.b.y) / 2;
        const nx = -(e.b.y - e.a.y);
        const ny = e.b.x - e.a.x;
        const len = Math.hypot(nx, ny) || 1;
        const bow = Math.min(len * 0.16, 26);
        ctx.quadraticCurveTo(mx + (nx / len) * bow, my + (ny / len) * bow, e.b.x, e.b.y);
        ctx.strokeStyle = e.call
          ? (related ? "rgba(242,118,46,.82)" : dim ? "rgba(242,118,46,.06)" : "rgba(242,118,46,.26)")
          : (related ? "rgba(236,234,223,.34)" : dim ? "rgba(236,234,223,.04)" : "rgba(236,234,223,.08)");
        ctx.lineWidth = e.call ? (related ? 1.8 : 1) : 0.85;
        ctx.stroke();
      }

      // 节点
      for (const n of scene.nodes) {
        const d = dimmed(n.id);
        const isFocus = focus === n.id;
        const isSel = selectedRef.current === n.id;
        ctx.globalAlpha = d ? 0.16 : 1;

        if (isFocus || isSel || n.entry || (near?.has(n.id) ?? false)) {
          ctx.beginPath();
          ctx.arc(n.x, n.y, n.r + 7, 0, Math.PI * 2);
          ctx.fillStyle = withAlpha(n.color, isFocus || isSel ? 0.26 : 0.13);
          ctx.fill();
        }

        ctx.beginPath();
        ctx.arc(n.x, n.y, n.r, 0, Math.PI * 2);
        ctx.fillStyle = n.color;
        ctx.shadowColor = withAlpha(n.color, 0.75);
        ctx.shadowBlur = isFocus || isSel ? 20 : 7;
        ctx.fill();
        ctx.shadowBlur = 0;

        if (isSel) {
          ctx.beginPath();
          ctx.arc(n.x, n.y, n.r + 3.2, 0, Math.PI * 2);
          ctx.strokeStyle = "#fff";
          ctx.lineWidth = 1.3;
          ctx.stroke();
        }

        // 标签：只在有焦点或节点够大时画，避免糊成一片
        const showLabel = isFocus || isSel || n.entry || (near?.has(n.id) ?? false) || n.r >= 5.4;
        if (showLabel) {
          const text = n.label.length > 18 ? `${n.label.slice(0, 17)}…` : n.label;
          ctx.font = "500 10px -apple-system, 'SF Pro Text', sans-serif";
          const tw = ctx.measureText(text).width;
          ctx.globalAlpha = d ? 0.08 : 0.82;
          ctx.fillStyle = "rgba(10,9,8,.72)";
          ctx.fillRect(n.x + n.r + 3, n.y - 7, tw + 4, 12);
          ctx.globalAlpha = d ? 0.12 : 1;
          ctx.fillStyle = isFocus || isSel ? "#fff" : "rgba(243,241,234,.72)";
          ctx.fillText(text, n.x + n.r + 5, n.y + 3);
        }
        ctx.globalAlpha = 1;
      }

      // 流动光点：只在没聚焦、且边数可控时跑，否则白烧 CPU
      if (!focus && scene.edges.length <= 600) {
        const t = (time / 2800) % 1;
        for (const e of scene.edges) {
          if (!e.call) continue;
          const phase = (t + (hashStr(e.a.id) % 100) / 100) % 1;
          const mx = (e.a.x + e.b.x) / 2;
          const my = (e.a.y + e.b.y) / 2;
          const nx = -(e.b.y - e.a.y);
          const ny = e.b.x - e.a.x;
          const len = Math.hypot(nx, ny) || 1;
          const bow = Math.min(len * 0.16, 26);
          const c1x = mx + (nx / len) * bow;
          const c1y = my + (ny / len) * bow;
          const qx = (1 - phase) * (1 - phase) * e.a.x + 2 * (1 - phase) * phase * c1x + phase * phase * e.b.x;
          const qy = (1 - phase) * (1 - phase) * e.a.y + 2 * (1 - phase) * phase * c1y + phase * phase * e.b.y;
          ctx.beginPath();
          ctx.arc(qx, qy, 1.7, 0, Math.PI * 2);
          ctx.fillStyle = "rgba(255,196,158,.95)";
          ctx.shadowColor = "rgba(242,118,46,.9)";
          ctx.shadowBlur = 7;
          ctx.fill();
          ctx.shadowBlur = 0;
        }
      }

      rafRef.current = requestAnimationFrame(draw);
    };

    rafRef.current = requestAnimationFrame(draw);
    return () => {
      disposed = true;
      cancelAnimationFrame(rafRef.current);
      sceneRef.current = EMPTY;
      sizeRef.current = { w: 0, h: 0 };
    };
  }, [props.nodes, props.edges]);

  // 命中检测：节点少时线性扫，节点多时先按 24px 网格分桶
  function pick(clientX: number, clientY: number): Placed | null {
    const host = hostRef.current;
    if (!host) return null;
    const box = host.getBoundingClientRect();
    const x = clientX - box.left;
    const y = clientY - box.top;
    let best: Placed | null = null;
    let bestD = 14;
    for (const n of sceneRef.current.nodes) {
      const d = Math.hypot(n.x - x, n.y - y);
      if (d < Math.max(n.r + 6, 7) && d < bestD) {
        bestD = d;
        best = n;
      }
    }
    return best;
  }

  return (
    <div
      ref={hostRef}
      className="galaxy-host"
      style={{ position: "absolute", inset: 0 }}
      data-testid="galaxy-pane"
      onMouseMove={(e) => {
        const hit = pick(e.clientX, e.clientY);
        hoverRef.current = hit?.id ?? null;
        (e.currentTarget as HTMLDivElement).style.cursor = hit ? "pointer" : "default";
      }}
      onMouseLeave={() => { hoverRef.current = null; }}
      onClick={(e) => {
        const hit = pick(e.clientX, e.clientY);
        if (hit) props.onSelectNode(hit.id);
      }}
    >
      <canvas ref={canvasRef} className="galaxy-canvas" />
    </div>
  );
}
