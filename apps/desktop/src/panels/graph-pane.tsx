// GraphPane — 画布容器：结构图（G6）+ 星图（canvas）两种读法，同一份数据。
//
// 结构图回答"这条调用怎么走"（精确端点 / 边类型 / 置信度）。
// 星图回答"这个项目长什么样"（规模 / 聚类 / 从哪下手）。
// 两者共享选中状态，切换视图不丢上下文。
import { useEffect, useMemo, useRef, useState } from "react";
import type { GraphLevel, GraphSelection, SnapshotData, DesktopTransport } from "../types";
import { G6GraphAdapter } from "../graph/g6-adapter";
import type { G6Like } from "../graph/g6-adapter";
import { GraphController } from "../graph/graph-controller";
import type { GraphSelectionStore } from "../state/graph-selection";
import { graphViewForLevel } from "../data/snapshot-reader";
import { GalaxyPane } from "./galaxy-pane";

export type GraphViewMode = "structure" | "galaxy";

export function GraphPane(props: {
  selection: GraphSelection;
  transport: DesktopTransport;
  snapshot?: SnapshotData | null;
  snapshotId?: string;
  store: GraphSelectionStore;
  level: GraphLevel;
  onLevelChange(level: GraphLevel): void;
  hasModuleGraph: boolean;
  projectLabel?: string;
  viewMode?: GraphViewMode;
  onViewModeChange?(mode: GraphViewMode): void;
  onAskAboutSelection?(): void;
  /** 沉浸态：顶栏/状态栏浮在图上，画布要给它们让出上下留白 */
  immersive?: boolean;
}) {
  const hostRef = useRef<HTMLDivElement | null>(null);
  const adapterRef = useRef<G6GraphAdapter | null>(null);
  const [multiSelect, setMultiSelect] = useState(false);
  const multiRef = useRef(false);
  multiRef.current = multiSelect;
  const viewMode: GraphViewMode = props.viewMode ?? "structure";

  const view = useMemo(
    () => (props.snapshot ? graphViewForLevel(props.snapshot, props.level) : null),
    [props.snapshot, props.level],
  );

  useEffect(() => {
    const host = hostRef.current;
    if (!host || !view || viewMode !== "structure") return;
    const hostEl: HTMLElement = host;
    const mountedView = view;
    let adapter: G6GraphAdapter | null = null;
    let disposed = false;

    async function mount() {
      const { buildIndex } = await import("../data/snapshot-reader");
      const index = props.snapshot
        ? buildIndex(props.snapshot, props.snapshotId ?? props.snapshot.generatedAt)
        : null;
      if (disposed || !index) return;
      const controller = new GraphController(props.store, index.snapshotId, () => multiRef.current);
      const g6mod = await import("@antv/g6");
      const factory = g6mod.Graph as unknown as G6Like;
      adapter = new G6GraphAdapter({
        onSelectNode: (id, add) => controller.onSelectNode(id, add),
        onFocusNode: (id) => controller.onFocusNode(id),
        onHoverNode: (id) => adapterRef.current?.setHover(id ? { type: "node", id } : null),
        onSelectEdge: (key, add) => controller.onSelectEdge(key, add),
        onHoverEdge: (key) => adapterRef.current?.setHover(key ? { type: "edge", id: key } : null),
        onCanvasClick: () => controller.onCanvasClick(),
      }, factory, hostEl);
      const ok = adapter.render(mountedView.nodes, mountedView.edges, { selection: props.selection, immersive: props.immersive });
      adapterRef.current = adapter;
      if (!ok) hostEl.dataset.g6Error = "render-failed";
    }
    void mount();

    return () => {
      disposed = true;
      adapterRef.current?.destroy();
      adapterRef.current = null;
    };
    // 层级 / 快照 / 视图变化才重挂；选择变化走 setSelection，避免力导向重来一遍
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [props.store, props.transport, props.snapshotId, props.level, view, viewMode]);

  // 容器尺寸变化（切沉浸 / 拖分隔条 / 缩窗口）要重算画布，否则图停在旧尺寸上
  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    let timer = 0;
    const ro = new ResizeObserver(() => {
      window.clearTimeout(timer);
      // 拖分隔条是连续的，debounce 一下，别每次像素变化都重画
      timer = window.setTimeout(() => {
        const adapter = adapterRef.current;
        const graph = adapter?.getGraph();
        const w = host.clientWidth;
        const h = host.clientHeight;
        if (!graph || w < 40 || h < 40) return;
        graph.resize?.(w, h);
        graph.fitView?.();
      }, 120);
    });
    ro.observe(host);
    return () => {
      window.clearTimeout(timer);
      ro.disconnect();
    };
  }, []);

  useEffect(() => {
    adapterRef.current?.setSelection(props.selection);
  }, [props.selection]);

  const levels: Array<{ id: GraphLevel; label: string; disabled?: boolean }> = [
    { id: "module", label: "模块", disabled: !props.hasModuleGraph },
    { id: "file", label: "文件" },
    { id: "symbol", label: "符号" },
  ];

  const crumb = useMemo(() => {
    const project = props.projectLabel ?? "项目";
    const sel = props.selection;
    if (sel.type === "none") return { project, path: null as string | null, label: null as string | null };
    if (sel.type === "node") {
      const found = props.snapshot?.graph.nodes.find((n) => n.id === sel.nodeId);
      return { project, path: found?.file ?? null, label: found?.label ?? null };
    }
    if (sel.type === "relation") return { project, path: null, label: sel.relationKey.slice(0, 24) };
    if (sel.type === "multi") {
      return { project, path: null, label: `多选 ${sel.nodeIds.length + sel.relationKeys.length} 项` };
    }
    return { project, path: null, label: "调用链" };
  }, [props.snapshot, props.selection, props.projectLabel]);

  // 星图节点只喂符号/文件/包，风险点等边缘 kind 不参与聚类
  const galaxyNodes = useMemo(
    () => (view ? view.nodes.filter((n) => n.kind !== "risk" && n.kind !== "related") : []),
    [view],
  );

  const isGalaxy = viewMode === "galaxy";

  return (
    <section className="panel graph" data-testid="graph-pane">
      <div className="canvas-bar">
        <div className="segmented" role="group" aria-label="视图">
          <button
            type="button"
            aria-pressed={!isGalaxy}
            data-testid="view-structure"
            onClick={() => props.onViewModeChange?.("structure")}
          >
            结构
          </button>
          <button
            type="button"
            aria-pressed={isGalaxy}
            data-testid="view-galaxy"
            onClick={() => props.onViewModeChange?.("galaxy")}
          >
            星图
          </button>
        </div>
        <span className="segmented-sep" aria-hidden="true" />
        <div
          className="graph-toolbar"
          data-testid="graph-level-switch"
          style={{ opacity: isGalaxy ? 0.4 : 1, pointerEvents: isGalaxy ? "none" : undefined }}
          onMouseDown={(e) => e.stopPropagation()}
          onClick={(e) => e.stopPropagation()}
        >
          {levels.map((item) => (
            <button
              key={item.id}
              type="button"
              className={props.level === item.id ? "active" : ""}
              disabled={item.disabled}
              data-testid={`graph-level-${item.id}`}
              onClick={() => props.onLevelChange(item.id)}
            >
              {item.label}
            </button>
          ))}
          <span className="graph-toolbar-sep" aria-hidden="true" />
          <button
            type="button"
            className={multiSelect ? "active" : ""}
            data-testid="graph-multi-select"
            aria-pressed={multiSelect}
            title="连续点选多条边或节点；按住 Shift 或 ⌘ 点击同样有效"
            onClick={() => setMultiSelect((v) => !v)}
          >
            多选
          </button>
        </div>
        <div className="spacer" />
        <button type="button" className="ghost-btn" onClick={() => props.onAskAboutSelection?.()}>
          问这个 ⌘J
        </button>
      </div>

      <div className="breadcrumb" data-testid="breadcrumb">
        <b>{crumb.project}</b>
        {crumb.path && (
          <>
            <span className="sep">/</span>
            <span>{crumb.path}</span>
          </>
        )}
        {crumb.label && (
          <>
            <span className="sep">·</span>
            <span className="accent">{crumb.label}</span>
          </>
        )}
        {!crumb.label && (
          <>
            <span className="sep">·</span>
            <span>{isGalaxy ? "星图 · 看规模与聚类" : "没选中，点图上的节点或边"}</span>
          </>
        )}
      </div>

      <div className={`graph-stage${isGalaxy ? " is-galaxy" : ""}`} data-testid="graph-stage">
        {isGalaxy ? (
          <GalaxyPane
            nodes={galaxyNodes}
            edges={view?.edges ?? []}
            selection={props.selection}
            onSelectNode={(id) => props.store.select({ type: "node", nodeId: id, snapshotId: props.snapshotId ?? "" })}
          />
        ) : (
          <div ref={hostRef} className="graph-host" data-testid="graph-host" style={{ width: "100%", height: "100%" }} />
        )}

        <div className="graph-legend">
          {isGalaxy ? (
            <>
              <span className="legend-item">
                <i className="legend-dot" style={{ background: "#8fbf6a", boxShadow: "0 0 6px #8fbf6a" }} />
                一团 = 一份文件
              </span>
              <span className="legend-item"><i className="legend-line call" />光点流向 = 调用方向</span>
              <span className="legend-item" style={{ opacity: 0.75 }}>点节点看它的边</span>
            </>
          ) : (
            <>
              <span className="legend-item"><i className="legend-line call" />调用</span>
              <span className="legend-item"><i className="legend-line weak" />其他关系</span>
              <span className="legend-item" style={{ opacity: 0.75 }}>悬停看邻居</span>
            </>
          )}
        </div>
      </div>
    </section>
  );
}
