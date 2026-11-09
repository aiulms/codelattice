// Workbench App shell（返工第二轮 A-fix / C-fix / E-fix）。
//
// 关键修复：
// - snapshot 加载后通过后端创建 session（不再前端自造 sessionId）
// - ConversationStore 接入 React subscription
// - "加入对话" 先调后端 sessionPin 再更新本地
// - Chat 携带 snapshotId + pinnedScope（必填）
// - Analyzer 完成后加载 publishedSnapshotId（不再依赖 snaps[0]）
// - modelAvailable 验证默认模型
// - stream cleanup 通过 requestId 匹配（不影响新请求）
import { useEffect, useMemo, useRef, useState, useCallback } from "react";
import type {
  DesktopTransport,
  GraphLevel,
  GraphSelection,
  InspectionRow,
  NavigationAction,
  SnapshotData,
  SnapshotNode,
  StreamHandle,
  ConversationContext,
  WorkspaceInspection,
} from "./types";
import { GraphSelectionStore } from "./state/graph-selection";
import { ConversationStore } from "./state/conversation";
import {
  attachConversationMemory,
  conversationMemoryShouldReset,
  formatRecentTurns,
  formatWorkingSetPrompt,
  removeWorkingSetItem,
  selectionWorkingId,
  upsertWorkingSet,
  visibleUserChatText,
  workingItemFromSelection,
  type WorkingSetItem,
} from "./state/working-set";
import { aggregateSelectionFacts, buildIndex, formatSelectionForChat, selectionHeadline } from "./data/snapshot-reader";
import type { AggregateFacts, SnapshotIndex } from "./data/snapshot-reader";
import { applyTheme, readTheme, type ThemeName } from "./theme";
import {
  formatExplainStylePrompt,
  readExplainStyle,
  resolveExplainStyle,
  writeExplainStyle,
  type ExplainStyle,
} from "./state/explain-style";
import { clampChatWidth, readChatWidth, writeChatWidth } from "./state/chat-layout";
import { EvidenceClient } from "./data/evidence-client";
import { collectStreamEvents } from "./data/stream-consumer";
import { DashboardPanel, computeDashboardFacts } from "./panels/dashboard";
import { InspectorPanel } from "./panels/inspector";
import { ChatPanel } from "./panels/chat";
import type { ChatMessage } from "./panels/chat";
import { GraphPane } from "./panels/graph-pane";
import { ModelPoolPanel } from "./panels/model-pool";
import { StructureTreePanel } from "./panels/structure-tree";
import { ProjectPickerPanel } from "./panels/project-picker";
import { buildStructureGuide, type StructureTreeItem } from "./state/structure-tree";

/** 目录路径 → 项目名；标题栏不显示整条路径，也不显示快照文件名。 */
function projectLabelOf(root: string): string {
  return root.split(/[\\/]/).filter(Boolean).pop() ?? root;
}

/** 按根路径已有分隔符拼接子路径；webview 无 node:path，禁止 import "node:path"。 */
function joinUnderRoot(root: string, relativePath: string): string {
  if (relativePath === ".") return root;
  const sep = root.includes("\\") && !root.includes("/") ? "\\" : "/";
  return `${root.replace(/[\\/]+$/, "")}${sep}${relativePath}`;
}

/** 分析失败文案：讲清楚哪个项目、失败在哪一步。 */
function analyzeFailureText(root: string | null, reason?: string | null): string {
  const who = root ? `「${projectLabelOf(root)}」` : "该项目";
  const detail = reason && reason.trim() ? reason.trim() : "未知原因";
  return `分析失败：${who} 没能生成快照。${detail}`;
}

export function WorkbenchApp(props: { transport: DesktopTransport }) {
  const [snapshot, setSnapshot] = useState<SnapshotData | null>(null);
  const [snapshotError, setSnapshotError] = useState<string | null>(null);
  const [analyzeError, setAnalyzeError] = useState<string | null>(null);
  const [selection, setSelection] = useState<GraphSelection>({ type: "none" });
  const [convContext, setConvContext] = useState<ConversationContext>(
    { sessionId: "", pinnedScope: null, snapshotId: "", stale: false }
  );
  // 对话是常驻列（默认展开），能收成 44px 竖条；不是覆盖式抽屉
  const [chatCollapsed, setChatCollapsed] = useState(false);
  // 右栏两个身份分开摆（概览 / 检查器），不再让同一块地突然换人
  const [railTab, setRailTab] = useState<"overview" | "inspect">("overview");
  const [viewMode, setViewMode] = useState<"structure" | "galaxy">("structure");
  const [booting, setBooting] = useState(true);
  const [paletteOpen, setPaletteOpen] = useState(false);
  const [paletteQuery, setPaletteQuery] = useState("");
  const [modelPoolOpen, setModelPoolOpen] = useState(false);
  const [messages, setMessages] = useState<ChatMessage[]>([]);
  const [streaming, setStreaming] = useState(false);
  const [modelAvailable, setModelAvailable] = useState(false);
  const [modelOptions, setModelOptions] = useState<{ id: string; model: string }[]>([]);
  const [defaultModelId, setDefaultModelId] = useState("");
  const [providerId, setProviderId] = useState("");
  const [analyzeState, setAnalyzeState] = useState("idle");
  // 运行中 CLI 最后一行 stderr 进度（合并可能数分钟，状态条要能看出没卡死）
  const [analyzeProgress, setAnalyzeProgress] = useState<string | null>(null);
  const [graphLevel, setGraphLevel] = useState<GraphLevel>("symbol");
  const [theme, setTheme] = useState<ThemeName>(() => readTheme());
  const [explainStyle, setExplainStyle] = useState<ExplainStyle>(() => readExplainStyle());
  const [chatWidth, setChatWidth] = useState(() => readChatWidth());
  const chatWidthRef = useRef(chatWidth);
  const [snapshotMeta, setSnapshotMeta] = useState<{ language: string; rootLabel: string } | null>(null);
  const [treeCollapsed, setTreeCollapsed] = useState(false);
  const [railCollapsed, setRailCollapsed] = useState(false);
  // 两种布局：分栏（各占一块）与沉浸（图铺满，面板浮在上面）
  const [layoutMode, setLayoutMode] = useState<"docked" | "focus">("docked");
  const [focusPanels, setFocusPanels] = useState({ tree: false, rail: false, chat: false });
  // 沉浸态下顶栏和工具条自动让位；鼠标贴到屏幕上沿才滑出来
  const [chromePeek, setChromePeek] = useState(true);
  const [workingSet, setWorkingSet] = useState<WorkingSetItem[]>([]);
  const workingSetRef = useRef<WorkingSetItem[]>([]);
  // 挑选态（多语言卡 3）：体检发现 ≥2 个可分析候选时挂起，等用户选一行
  const [picker, setPicker] = useState<{ root: string; inspection: WorkspaceInspection } | null>(null);

  const selStoreRef = useRef<GraphSelectionStore | null>(null);
  if (!selStoreRef.current) selStoreRef.current = new GraphSelectionStore();
  const selStore = selStoreRef.current;

  const convStoreRef = useRef<ConversationStore | null>(null);
  if (!convStoreRef.current) convStoreRef.current = new ConversationStore("");
  const convStore = convStoreRef.current;

  const indexRef = useRef<SnapshotIndex | null>(null);
  const evidenceRef = useRef<EvidenceClient | null>(null);
  const activeStreamRef = useRef<StreamHandle | null>(null);
  const activeSessionIdRef = useRef("");
  const mountedRef = useRef(true);
  const analyzePollRef = useRef<ReturnType<typeof setInterval> | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
      if (analyzePollRef.current) {
        clearInterval(analyzePollRef.current);
        analyzePollRef.current = null;
      }
    };
  }, []);

  useEffect(() => {
    applyTheme(theme);
  }, [theme]);
  useEffect(() => {
    chatWidthRef.current = chatWidth;
  }, [chatWidth]);

  function changeExplainStyle(next: ExplainStyle) {
    setExplainStyle(next);
    writeExplainStyle(next);
  }

  const resizingRef = useRef(false);

  function onChatResizePointerDown(event: { preventDefault(): void; clientX: number }) {
    event.preventDefault();
    if (resizingRef.current) return;
    resizingRef.current = true;
    const startX = event.clientX;
    const startW = chatWidthRef.current;
    const onMove = (ev: { clientX: number }) => {
      setChatWidth(clampChatWidth(startW + (startX - ev.clientX)));
    };
    const onUp = () => {
      resizingRef.current = false;
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("mousemove", onMove);
      window.removeEventListener("pointerup", onUp);
      window.removeEventListener("mouseup", onUp);
      writeChatWidth(chatWidthRef.current);
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("mousemove", onMove);
    window.addEventListener("pointerup", onUp);
    window.addEventListener("mouseup", onUp);
  }

  const epochRef = useRef<{ sessionId: string; snapshotId: string } | null>(null);

  function resetConversationWorkspace() {
    workingSetRef.current = [];
    setWorkingSet([]);
    setMessages([]);
    selStore.dispatch({ type: "clear" });
    const handle = activeStreamRef.current;
    if (handle) {
      activeStreamRef.current = null;
      setStreaming(false);
      void handle.cancel();
    }
  }

  useEffect(() => {
    const next = { sessionId: convContext.sessionId, snapshotId: convContext.snapshotId };
    if (conversationMemoryShouldReset(epochRef.current, next)) {
      resetConversationWorkspace();
    }
    epochRef.current = next.sessionId ? next : null;
    // 工作集跟会话走；selStore 稳定，不列入 deps。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [convContext.sessionId, convContext.snapshotId]);

  useEffect(() => {
    if (!snapshot) return;
    // 默认进符号图：模块图只有几个点，打开就是一张空图，用户第一眼看不到东西
    setGraphLevel("symbol");
  }, [snapshot]);

  // 订阅 stores → React state
  useEffect(() => {
    const unsub1 = selStore.subscribe((s) => setSelection(s));
    const unsub2 = convStore.subscribe((ctx) => setConvContext(ctx));
    return () => { unsub1(); unsub2(); };
  }, [selStore, convStore]);

  // 初始 snapshot 加载 + 创建 session + 检查模型可用性
  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const snaps = await props.transport.listSnapshots();
        if (cancelled) return;
        if (snaps.length === 0) return;
        const data = await props.transport.loadSnapshot(snaps[0].id);
        if (cancelled || !data) return;
        const index = buildIndex(data, snaps[0].id);
        indexRef.current = index;
        evidenceRef.current = new EvidenceClient(props.transport, index, data);
        setSnapshotMeta({ language: snaps[0].language, rootLabel: snaps[0].rootLabel });
        setSnapshot(data);
        // 通过后端创建 session
        try {
          const sessionId = await props.transport.sessionCreate(index.snapshotId);
          if (cancelled) {
            void props.transport.sessionClose(sessionId).catch(() => {});
          } else {
            activeSessionIdRef.current = sessionId;
            convStore.dispatch({ type: "replace-session", sessionId, snapshotId: index.snapshotId });
          }
        } catch (e) {
          if (!cancelled) setSnapshotError(`session 创建失败：${String(e)}`);
        }
      } catch (e) {
        if (!cancelled) setSnapshotError(String((e as Error)?.message ?? e));
      } finally {
        // 无论有没有快照都要退出启动态，否则空状态永远不出现
        if (!cancelled) setBooting(false);
      }
    })();
    return () => {
      cancelled = true;
      const sessionId = activeSessionIdRef.current;
      activeSessionIdRef.current = "";
      if (sessionId) void props.transport.sessionClose(sessionId).catch(() => {});
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [props.transport]);

  // 模型池刷新：启动时与模型池面板关闭后拉取，供 Chat 模型选择器使用。
  const refreshModels = useCallback(async () => {
    try {
      const info = await props.transport.modelsList();
      // model 字段仅用于选择器展示，缺失不视为不可用
      const list = (info.models ?? [])
        .map((raw) => raw as { id?: unknown; model?: unknown })
        .filter((m): m is { id: string; model?: unknown } => typeof m.id === "string")
        .map((m) => ({ id: m.id, model: typeof m.model === "string" ? m.model : "" }));
      setModelOptions(list);
      setDefaultModelId(info.default ?? "");
      setModelAvailable(list.length > 0 && !!info.default);
      // 已选模型被删除时回退默认，避免后端 "model not found"
      setProviderId((current) => (current && list.some((m) => m.id === current) ? current : ""));
    } catch {
      setModelAvailable(false);
    }
  }, [props.transport]);

  useEffect(() => {
    if (!modelPoolOpen) void refreshModels();
  }, [modelPoolOpen, refreshModels]);

  const dashboardFacts = useMemo(
    () => (snapshot && indexRef.current ? computeDashboardFacts(snapshot, indexRef.current) : null),
    [snapshot],
  );

  const hasModuleGraph = (snapshot?.moduleGraph?.modules.length ?? 0) > 0;
  const aggregateFacts = useMemo(
    () => (snapshot ? aggregateSelectionFacts(snapshot, graphLevel, selection) : null),
    [snapshot, graphLevel, selection],
  );

  const inspectorData = useMemo(() => {
    const evidence = evidenceRef.current;
    if (!evidence || aggregateFacts) return { node: null, edge: null };
    if (selection.type === "node") return { node: evidence.getNodeContextPreview(selection.nodeId), edge: null };
    if (selection.type === "relation") {
      return { node: null, edge: evidence.getEdgeEvidencePreview(selection.relationKey) };
    }
    return { node: null, edge: null };
  }, [selection, aggregateFacts]);

  function changeGraphLevel(next: GraphLevel) {
    setGraphLevel(next);
    selStore.dispatch({ type: "clear" });
  }

  function jumpToSymbol(nodeId: string) {
    setGraphLevel("symbol");
    const index = indexRef.current;
    if (index) selStore.select({ type: "node", nodeId, snapshotId: index.snapshotId });
  }

  function jumpToTreeItem(item: StructureTreeItem) {
    // 不走 changeGraphLevel：那条路径会先清空选择，文件点击就会丢高亮。
    if (!item.nodeId || !item.jumpLevel) return;
    const index = indexRef.current;
    if (!index) return;
    setGraphLevel(item.jumpLevel);
    selStore.select({ type: "node", nodeId: item.nodeId, snapshotId: index.snapshotId });
  }

  // E-fix: Inspector preview → full async
  // 先显示 preview（确定性），再异步拉取 full evidence 替换。
  const [inspectorFull, setInspectorFull] = useState<{
    node: import("./types").NodeContextBundle | null;
    edge: import("./types").EdgeEvidenceBundle | null;
    selectionKey: string;
  }>({ node: null, edge: null, selectionKey: "" });

  useEffect(() => {
    const evidence = evidenceRef.current;
    if (!evidence || selection.type === "none" || selection.type === "multi" || aggregateFacts) return;
    const selKey = selection.type === "node" ? selection.nodeId
      : selection.type === "relation" ? selection.relationKey
      : selection.chainId;
    let cancelled = false;
    setInspectorFull({ node: null, edge: null, selectionKey: "" });

    if (selection.type === "node") {
      void evidence.getNodeContextFull(selection.snapshotId, selection.nodeId).then((full) => {
        if (!cancelled) setInspectorFull({ node: full, edge: null, selectionKey: selKey });
      }).catch(() => {});
    } else if (selection.type === "relation") {
      void evidence.getEdgeEvidenceFull(selection.snapshotId, selection.relationKey, selection.occurrenceKey).then((full) => {
        if (!cancelled) setInspectorFull({ node: null, edge: full, selectionKey: selKey });
      }).catch(() => {});
    }
    return () => { cancelled = true; };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selection, graphLevel]);

  // ── 模型流 ────────────────────────────────────────────────────────────

  async function consumeStream(handle: StreamHandle, placeholderText: string) {
    activeStreamRef.current = handle;
    setStreaming(true);
    setMessages((prev) => [...prev, { role: "assistant", text: placeholderText, requestId: handle.requestId }]);
    try {
      const acc = await collectStreamEvents(handle.events, (progress) => {
        setMessages((prev) =>
          prev.map((m) => m.role === "assistant" && m.requestId === handle.requestId
            ? { ...m, text: progress.text } : m),
        );
      });
      setMessages((prev) =>
        prev.map((m) => m.role === "assistant" && m.requestId === handle.requestId
          ? { ...m, text: acc.text, claims: acc.claims, navigationActions: acc.navigationActions, error: acc.error }
          : m),
      );
    } catch (e) {
      setMessages((prev) =>
        prev.map((m) => m.role === "assistant" && m.requestId === handle.requestId
          ? { ...m, error: String(e) } : m),
      );
    } finally {
      if (activeStreamRef.current?.requestId === handle.requestId) {
        activeStreamRef.current = null;
        setStreaming(false);
      }
    }
  }

  function aggregatePrompt(facts: AggregateFacts): string {
    const rows = facts.rows.map(([k, v]) => `${k}：${v}`).join("\n");
    const lead = facts.kicker === "多选"
      ? `请分别解释这些已选中的图元素（已有边向上归并，不是新推断的依赖）：${facts.title}`
      : `请解释这条${facts.kicker}关系（已有边向上归并，不是新推断的依赖）：${facts.title}`;
    return [
      lead,
      rows,
      "约束：不要推断 snapshot 里没有的依赖；`(unknown)` 是没有文件路径的符号占位模块，不是未知第三方库；`external-command-invocation` 表示 Shell 调用了外部命令；最弱置信是这组底层边里最低的一条，不是平均值。",
    ].filter(Boolean).join("\n");
  }

  function rememberCurrentSelection(): WorkingSetItem[] {
    if (!snapshot || selection.type === "none") return workingSetRef.current;
    const block = formatSelectionForChat(snapshot, graphLevel, selection);
    const label = selectionHeadline(aggregateFacts, selection) ?? "当前选择";
    const item = workingItemFromSelection(selection, label, block ?? label);
    if (!item) return workingSetRef.current;
    const next = upsertWorkingSet(workingSetRef.current, item);
    workingSetRef.current = next;
    setWorkingSet(next);
    return next;
  }

  async function runExplain() {
    if (selection.type === "none") return;
    rememberCurrentSelection();
    if (aggregateFacts) {
      await sendChat(aggregatePrompt(aggregateFacts));
      return;
    }
    const title = selectionHeadline(null, selection) ?? "当前选择";
    const block = snapshot ? formatSelectionForChat(snapshot, graphLevel, selection) : null;
    await sendChat(
      [
        `请解释这个图元素：${title}`,
        block,
        "约束：不要推断 snapshot 里没有的依赖。",
      ].filter(Boolean).join("\n"),
    );
  }

  async function sendChat(text: string) {
    const discussed = rememberCurrentSelection();
    setMessages((prev) => [...prev, {
      role: "user",
      text: visibleUserChatText(
        text,
        aggregateFacts?.title ?? selectionHeadline(null, selection),
      ),
    }]);
    try {
      const ctx = convStore.getState();
      if (!ctx.sessionId) {
        setMessages((prev) => [...prev, { role: "assistant", text: "会话未初始化，请刷新页面。", error: "no session" }]);
        return;
      }
      if (ctx.stale) {
        setMessages((prev) => [...prev, {
          role: "assistant",
          text: "当前会话仍绑定旧 snapshot，请重新选择范围或等待新会话创建。",
          error: "stale session",
        }]);
        return;
      }
      const handle = await props.transport.chat({
        sessionId: ctx.sessionId,
        message: attachConversationMemory(text, {
          workingSetBlock: formatWorkingSetPrompt(discussed, selectionWorkingId(selection)),
          currentSelectionBlock: snapshot ? formatSelectionForChat(snapshot, graphLevel, selection) : null,
          recentTurns: formatRecentTurns(
            messages.map((m) => ({ role: m.role, text: m.text })),
            4,
          ),
          styleBlock: formatExplainStylePrompt(resolveExplainStyle(explainStyle, text)),
        }),
        providerId,
        snapshotId: ctx.snapshotId,
        pinnedScope: ctx.pinnedScope,
      });
      await consumeStream(handle, "");
    } catch (e) {
      setStreaming(false);
      setMessages((prev) => [...prev, { role: "assistant", text: `Chat 失败：${String(e)}`, error: String(e) }]);
    }
  }

  async function cancelStream() {
    const handle = activeStreamRef.current;
    if (!handle) return;
    await handle.cancel();
    if (activeStreamRef.current?.requestId === handle.requestId) {
      activeStreamRef.current = null;
      setStreaming(false);
    }
  }

  function navigateFromAction(action: NavigationAction) {
    const index = indexRef.current;
    if (!index) return;
    const result = selStore.navigate(action, index.snapshotId, {
      node: (id) => index.nodeById.has(id),
      relation: (key) => index.relationByKey.has(key),
    }, () => window.confirm("该导航目标属于另一个 snapshot，是否确认切换？"));
    if (result.kind === "rejected") {
      setMessages((prev) => [...prev, { role: "assistant", text: `导航被拒绝：${result.reason}` }]);
    }
  }

  // "加入对话"：先调后端 sessionPin，成功后再更新本地
  async function joinConversation() {
    if (selection.type === "none") return;
    if (aggregateFacts || selection.type === "multi") {
      if (aggregateFacts) await sendChat(aggregatePrompt(aggregateFacts));
      return;
    }
    const index = indexRef.current;
    if (!index) return;
    const scopeType = selection.type === "relation" ? "edge" : selection.type;
    const scopeId = selection.type === "node" ? selection.nodeId
      : selection.type === "relation" ? selection.relationKey
      : selection.chainId;
    const ctx = convStore.getState();
    if (!ctx.sessionId) return;
    try {
      await props.transport.sessionPin(ctx.sessionId, scopeType, scopeId, index.snapshotId);
      // 后端成功后再更新前端
      convStore.dispatch({ type: "pin", scopeType, id: scopeId, snapshotId: index.snapshotId });
    } catch (e) {
      setMessages((prev) => [...prev, { role: "assistant", text: `Pin 失败：${String(e)}`, error: String(e) }]);
    }
  }

  // ── Analyzer ──────────────────────────────────────────────────────────

  // 轮询共享段（P2 抽出）：analyze / analyzeWorkspace 启动后轮询到终态，
  // 加载产物快照并切换会话。meta 由调用方给：单项目来自体检行，
  // 合并来自产物快照的 languages[]（rootLabel 一律由调用方决定）。
  const pollAnalyzeCompletion = useCallback(async (
    analyzeRoot: string,
    buildMeta: (data: SnapshotData) => { language: string; rootLabel: string },
  ) => {
    if (analyzePollRef.current) {
      clearInterval(analyzePollRef.current);
      analyzePollRef.current = null;
    }
    // 终态处理含 loadSnapshot/sessionCreate，可能超过 2s；禁止重叠 tick 双开会话。
    let tickInFlight = false;
    const tick = async () => {
      if (tickInFlight) return;
      tickInFlight = true;
      try {
        const status = await props.transport.analyzeStatus();
        if (!mountedRef.current) return;
        setAnalyzeState(status.state);
        if (status.state === "Running") {
          // 合并可能数分钟：CLI stderr 最后一行透到状态条，避免用户以为卡死
          setAnalyzeProgress(status.progress ?? null);
        }
        if (["Completed", "Failed", "Cancelled"].includes(status.state)) {
          if (analyzePollRef.current) {
            clearInterval(analyzePollRef.current);
            analyzePollRef.current = null;
          }
          setAnalyzeProgress(null);
          // 失败必须说明原因：后端已经返回 error，之前被整段丢弃，
          // 用户只看到按钮闪一下、图还停在旧快照。
          if (status.state === "Failed") {
            setAnalyzeError(analyzeFailureText(analyzeRoot, status.error));
            setAnalyzeState("idle");
            return;
          }
          if (status.state === "Cancelled") {
            setAnalyzeState("idle");
            return;
          }
          if (status.state === "Completed" && !status.publishedSnapshotId) {
            setAnalyzeError(analyzeFailureText(analyzeRoot, "分析结束但没有产出可加载的快照"));
            setAnalyzeState("idle");
            return;
          }
          if (status.state === "Completed" && status.publishedSnapshotId) {
            // 加载精确的 publishedSnapshotId（不依赖 snaps[0] 排序）
            const data = await props.transport.loadSnapshot(status.publishedSnapshotId);
            const index = buildIndex(data, status.publishedSnapshotId);
            indexRef.current = index;
            evidenceRef.current = new EvidenceClient(props.transport, index, data);
            const newSessionId = await props.transport.sessionCreate(index.snapshotId);
            if (!mountedRef.current) {
              await props.transport.sessionClose(newSessionId).catch(() => {});
              return;
            }
            const oldSessionId = activeSessionIdRef.current;
            activeSessionIdRef.current = newSessionId;
            if (oldSessionId) {
              await props.transport.sessionClose(oldSessionId).catch(() => {});
            }
            convStore.dispatch({
              type: "replace-session",
              sessionId: newSessionId,
              snapshotId: index.snapshotId,
            });
            setSnapshotMeta(buildMeta(data));
            setSnapshot(data);
            setAnalyzeState("idle");
          }
        }
      } catch (e) {
        // 轮询本身出错同样要说话，不能静默停表。
        if (analyzePollRef.current) {
          clearInterval(analyzePollRef.current);
          analyzePollRef.current = null;
        }
        setAnalyzeProgress(null);
        setAnalyzeError(analyzeFailureText(analyzeRoot, String(e)));
        setAnalyzeState("idle");
      } finally {
        tickInFlight = false;
      }
    };
    // 立即打一枪：否则 setInterval 首拍要等 2s，合并进程已在跑却显示 starting、取消按钮也不出。
    void tick();
    analyzePollRef.current = setInterval(() => { void tick(); }, 2000);
  }, [props.transport, convStore]);

  // 第二段：以体检行为准分析。语言与标签全部来自所选行（多语言卡 3），
  // 轮询/加载/会话切换逻辑保持原样。
  const startAnalyze = useCallback(async (root: string, row: InspectionRow) => {
    // analyzable 行在 CLI 契约里必有 language；缺席视为 inspect 契约破坏，
    // 显式报错，禁止回退 "rust"。提出局部常量：闭包内 TS 无法保持参数窄化。
    const language = row.language;
    if (!language) {
      setAnalyzeError(analyzeFailureText(root, `体检行 ${row.relativePath} 缺少 language 字段（inspect 契约破坏）`));
      setAnalyzeState("idle");
      return;
    }
    const analyzeRoot = joinUnderRoot(root, row.relativePath);
    // 标签来自所选行；"." 行没有子段时才回落对话框根目录名
    const rootLabel = row.name
      ?? (row.relativePath === "." ? projectLabelOf(root) : projectLabelOf(row.relativePath));
    try {
      setAnalyzeState("starting");
      setAnalyzeProgress(null);
      await props.transport.analyze(analyzeRoot, language);
      void pollAnalyzeCompletion(analyzeRoot, () => ({ language, rootLabel }));
    } catch (e) {
      setAnalyzeState("idle");
      setAnalyzeError(analyzeFailureText(analyzeRoot, String(e)));
    }
  }, [props.transport, pollAnalyzeCompletion]);

  // P2：多语言合并分析。root 是对话框选中的工作区根，语言与根目录名来自
  // 合并产物（languages[] 字母序）；轮询/取消/发布守卫与单项目同一条链。
  const startAnalyzeWorkspace = useCallback(async (root: string) => {
    try {
      setAnalyzeState("starting");
      setAnalyzeProgress(null);
      await props.transport.analyzeWorkspace(root);
      void pollAnalyzeCompletion(root, (data) => ({
        language: data.languages?.length ? data.languages.join(" · ") : "multi",
        rootLabel: projectLabelOf(root),
      }));
    } catch (e) {
      setAnalyzeState("idle");
      setAnalyzeError(analyzeFailureText(root, String(e)));
    }
  }, [props.transport, pollAnalyzeCompletion]);

  // 第一段：选目录 → 体检 → 单候选直通 / 零候选报错 / 多候选进挑选态。
  // 一切语言信息来自 inspect 信封，前端不自建检测（stop-line）。
  const selectAndAnalyze = useCallback(async () => {
    try {
      setAnalyzeError(null);
      setAnalyzeState("selecting");
      const root = await props.transport.selectProjectDirectory();
      if (!root) { setAnalyzeState("idle"); return; }

      let inspection: WorkspaceInspection;
      try {
        inspection = await props.transport.inspect(root);
      } catch (e) {
        setAnalyzeError(analyzeFailureText(root, `文件夹体检失败：${String(e)}`));
        setAnalyzeState("idle");
        return;
      }

      const candidates = [...inspection.projects, ...inspection.sourceOnlyAreas]
        .filter((row) => row.analyzable);
      if (candidates.length === 0) {
        const unsupportedCount = inspection.unsupportedAreas.length;
        const hint = unsupportedCount > 0 ? `检测到 ${unsupportedCount} 个暂不支持的语言区域。` : "";
        setAnalyzeError(analyzeFailureText(root, `未发现可分析项目。${hint}`.trim()));
        setAnalyzeState("idle");
        return;
      }
      if (candidates.length === 1) {
        // 单候选直通：保持既有单项目体验零回归
        await startAnalyze(root, candidates[0]);
        return;
      }
      // ≥2 候选：进入挑选态，等用户选择或取消
      setAnalyzeState("idle");
      setPicker({ root, inspection });
    } catch (e) {
      setAnalyzeState("idle");
      setAnalyzeError(analyzeFailureText(null, String(e)));
    }
  }, [props.transport, startAnalyze]);

  /** 挑选器选中一行：卸载挑选器后进现有 analyze 轮询。 */
  function pickProjectRow(row: InspectionRow) {
    const root = picker?.root;
    setPicker(null);
    if (!root) return;
    void startAnalyze(root, row);
  }

  /** 挑选器「全部分析（合并）」：卸载挑选器后进 analyze-workspace 合并轮询（P2）。 */
  function pickProjectAll() {
    const root = picker?.root;
    setPicker(null);
    if (!root) return;
    void startAnalyzeWorkspace(root);
  }

  const cancelAnalyze = useCallback(async () => {
    try { await props.transport.analyzeCancel(); setAnalyzeState("Cancelled"); } catch { /* ignore */ }
  }, [props.transport]);

  const treeGuide = useMemo(
    () => (snapshot ? buildStructureGuide(snapshot) : null),
    [snapshot],
  );
  const selectedTreeNodeId = selection.type === "node" ? selection.nodeId : null;

  // 从"没选中"变成"选中"时才自动切到检查页；用户自己点回概览不抢
  const prevSelType = useRef<string>("none");
  useEffect(() => {
    if (selection.type !== "none" && prevSelType.current === "none") setRailTab("inspect");
    prevSelType.current = selection.type;
  }, [selection]);

  useEffect(() => {
    if (layoutMode !== "focus") {
      setChromePeek(true);
      return;
    }
    setChromePeek(true);
    // 进来先给两秒看清楚有顶栏，之后自己让开
    const hide = window.setTimeout(() => setChromePeek(false), 2600);
    function onMove(e: MouseEvent) {
      if (e.clientY <= 12) {
        window.clearTimeout(hide);
        setChromePeek(true);
      } else if (e.clientY > 84) {
        setChromePeek(false);
      }
    }
    window.addEventListener("mousemove", onMove);
    return () => {
      window.clearTimeout(hide);
      window.removeEventListener("mousemove", onMove);
    };
  }, [layoutMode]);

  // 键盘：⌘K 搜索 / ⌘J 对话开合 / Esc 关面板
  useEffect(() => {
    function onKey(e: KeyboardEvent) {
      const meta = e.metaKey || e.ctrlKey;
      if (meta && e.key.toLowerCase() === "k") {
        e.preventDefault();
        if (snapshot) setPaletteOpen((v) => !v);
      } else if (meta && e.shiftKey && e.key.toLowerCase() === "f") {
        e.preventDefault();
        setLayoutMode((v) => (v === "focus" ? "docked" : "focus"));
      } else if (meta && e.key.toLowerCase() === "j") {
        e.preventDefault();
        if (layoutMode === "focus") setFocusPanels((p) => ({ ...p, chat: !p.chat }));
        else setChatCollapsed((v) => !v);
      } else if (e.key === "Escape") {
        setPaletteOpen(false);
      }
    }
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [snapshot, layoutMode]);

  return (
    <div
      className={`workbench${layoutMode === "focus" && !chromePeek ? " chrome-hidden" : ""}`}
      data-mode={layoutMode}
      // 星图是深色舞台，浅色顶栏压上去就是一条灰带；让它跟着画布换配色
      data-surface={theme === "dark" || viewMode === "galaxy" ? "dark" : "light"}
    >
      <header className="wb-header">
        <div className="wb-brand">
          <i className="wb-mark" aria-hidden="true" />
          <span className="wb-title">CodeLattice</span>
        </div>
        <span className="wb-divider" aria-hidden="true" />
        <span className="wb-snapshot" data-testid="snapshot-label">
          {snapshotMeta ? snapshotMeta.rootLabel : snapshot ? "已加载快照" : "未打开项目"}
          {snapshotMeta && " · "}
          {snapshotMeta && <span className="wb-snapshot-meta">{snapshotMeta.language}</span>}
        </span>

        <button
          type="button"
          className="wb-search"
          onClick={() => setPaletteOpen(true)}
          aria-label="搜索符号、文件"
          disabled={!snapshot}
        >
          <svg width="12" height="12" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.6">
            <circle cx="7" cy="7" r="4.5" /><path d="M10.5 10.5L14 14" strokeLinecap="round" />
          </svg>
          <span>搜索符号、文件、调用</span>
          <kbd>⌘K</kbd>
        </button>

        <div className="wb-actions">
          <label className="wb-model-picker">
            <select
              id="chat-model-select"
              data-testid="chat-model-select"
              aria-label="当前模型"
              value={providerId}
              disabled={!modelAvailable}
              onChange={(event) => setProviderId(event.target.value)}
            >
              <option value="">
                {defaultModelId ? `默认 · ${defaultModelId}` : "未配置模型"}
              </option>
              {modelOptions.map((m) => (
                <option key={m.id} value={m.id}>{m.id}{m.model ? ` · ${m.model}` : ""}</option>
              ))}
            </select>
          </label>

          {!(analyzeState === "Running" || analyzeState === "starting") && (
            <button
              type="button"
              className="btn-primary"
              onClick={selectAndAnalyze}
              data-testid="analyze-btn"
              disabled={analyzeState === "selecting"}
            >
              <svg width="11" height="11" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.8">
                <path d="M3 12.5V7M8 12.5V3.5M13 12.5v-3" strokeLinecap="round" />
              </svg>
              {analyzeState === "idle" || analyzeState === "Cancelled" ? "分析项目" : "选择中…"}
            </button>
          )}
          {(analyzeState === "Running" || analyzeState === "starting") && (
            <button
              type="button"
              className="btn-ghost"
              onClick={cancelAnalyze}
              data-testid="analyze-cancel-btn"
            >
              取消分析
            </button>
          )}

          <button
            type="button"
            className={`icon-btn${modelPoolOpen ? " active" : ""}`}
            onClick={() => setModelPoolOpen(!modelPoolOpen)}
            data-testid="settings-toggle"
            title="设置"
            aria-label="设置"
          >
            <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4">
              <circle cx="8" cy="8" r="2.2" />
              <path d="M8 1.6v1.6M8 12.8v1.6M14.4 8h-1.6M3.2 8H1.6M12.5 3.5l-1.1 1.1M4.6 11.4l-1.1 1.1M12.5 12.5l-1.1-1.1M4.6 4.6L3.5 3.5" strokeLinecap="round" />
            </svg>
          </button>
          <button
            type="button"
            className="icon-btn"
            onClick={() => setTheme(theme === "dark" ? "light" : "dark")}
            title={theme === "dark" ? "切到亮色" : "切到暗色"}
            aria-label="切换主题"
          >
            <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4">
              <path d="M8 1.5a6.5 6.5 0 100 13 3 3 0 010-6 3 3 0 000-7z" strokeLinejoin="round" />
            </svg>
          </button>
          <button
            type="button"
            className={`icon-btn${layoutMode === "focus" ? " active" : ""}`}
            onClick={() => setLayoutMode((v) => (v === "focus" ? "docked" : "focus"))}
            data-testid="layout-toggle"
            title={layoutMode === "focus" ? "退出沉浸（⌘⇧F）" : "沉浸模式：图铺满（⌘⇧F）"}
            aria-label={layoutMode === "focus" ? "退出沉浸模式" : "进入沉浸模式"}
            aria-pressed={layoutMode === "focus"}
          >
            <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4">
              {layoutMode === "focus" ? (
                <path d="M6 2H3.5A1.5 1.5 0 002 3.5V6M10 2h2.5A1.5 1.5 0 0114 3.5V6M6 14H3.5A1.5 1.5 0 012 12.5V10M10 14h2.5a1.5 1.5 0 001.5-1.5V10" strokeLinecap="round" />
              ) : (
                <path d="M2 6V3.5A1.5 1.5 0 013.5 2H6M10 2h2.5A1.5 1.5 0 0114 3.5V6M14 10v2.5a1.5 1.5 0 01-1.5 1.5H10M6 14H3.5A1.5 1.5 0 012 12.5V10" strokeLinecap="round" />
              )}
            </svg>
          </button>
          <button
            type="button"
            className={`icon-btn${(layoutMode === "focus" ? focusPanels.chat : !chatCollapsed) ? " active" : ""}`}
            onClick={() => {
              if (layoutMode === "focus") setFocusPanels((p) => ({ ...p, chat: !p.chat }));
              else setChatCollapsed((v) => !v);
            }}
            data-testid="chat-toggle"
            title={chatCollapsed ? "展开对话 ⌘J" : "收起对话 ⌘J"}
            aria-label={chatCollapsed ? "展开对话" : "收起对话"}
          >
            <svg width="14" height="14" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.4">
              <path d="M13.5 8.6c0 2.5-2.5 4.5-5.5 4.5-1 0-2-.2-2.8-.6L2 13.5l1.2-2.6A4.3 4.3 0 012.5 8.6C2.5 6.1 5 4.1 8 4.1s5.5 2 5.5 4.5z" strokeLinejoin="round" />
            </svg>
          </button>
        </div>
      </header>
      {analyzeError && (
        <div className="wb-banner" role="alert" data-testid="analyze-error">
          <span className="wb-banner-text">{analyzeError}</span>
          <button type="button" onClick={() => setAnalyzeError(null)} data-testid="analyze-error-dismiss">
            知道了
          </button>
        </div>
      )}
      {(analyzeState === "Running" || analyzeState === "starting") && (
        <div className="wb-progress" aria-live="polite">
          <span>{analyzeState === "starting" ? "启动分析器" : "分析中"}</span>
          <span className="wb-progress-bar"><i /></span>
          <span>{analyzeProgress ?? (analyzeState === "starting" ? "正在拉起进程…" : "正在解析源码…")}</span>
        </div>
      )}
      {layoutMode === "focus" && !chromePeek && <div className="chrome-handle" aria-hidden="true" />}
      <div className="wb-body" data-mode={layoutMode} data-focus-chat={focusPanels.chat ? "on" : "off"}>
        {picker && (
          <ProjectPickerPanel
            inspection={picker.inspection}
            onSelect={pickProjectRow}
            onAnalyzeAll={pickProjectAll}
            onCancel={() => setPicker(null)}
          />
        )}

        {!snapshot && !snapshotError && !booting && !picker ? (
          <div className="empty-canvas">
            <div className="empty-mark">
              <svg width="22" height="22" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.2">
                <rect x="2" y="2" width="5" height="5" rx="1.1" />
                <rect x="9" y="2" width="5" height="5" rx="1.1" />
                <rect x="2" y="9" width="5" height="5" rx="1.1" />
                <path d="M11.5 9.6v3.8M9.6 11.5h3.8" strokeLinecap="round" />
              </svg>
            </div>
            <h1>先选一个项目</h1>
            <p>读源码做静态分析，不执行你的代码</p>
            <div className="empty-actions">
              <button type="button" className="btn-primary" onClick={() => void selectAndAnalyze()}>
                <svg width="11" height="11" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.7">
                  <path d="M1.8 4.5A1.5 1.5 0 013.3 3h3l1.4 1.6h5A1.5 1.5 0 0114.2 6v6.1a1.4 1.4 0 01-1.4 1.4H3.3a1.5 1.5 0 01-1.5-1.5z" strokeLinejoin="round" />
                </svg>
                选择文件夹
              </button>
            </div>
            <div className="empty-foot">分析在本机跑完 · 代码和快照都不离开这台机器</div>
          </div>
        ) : (
          <>
            <nav
              className={`panel tree${layoutMode === "docked" && treeCollapsed ? " collapsed" : ""}${layoutMode === "focus" && !focusPanels.tree ? " focus-hidden" : ""}`}
              data-testid="tree"
            >
              <div className="panel-head">
                {!(layoutMode === "docked" && treeCollapsed) && <h2>结构</h2>}
                <button
                  type="button"
                  className="panel-collapse"
                  data-testid="tree-collapse"
                  aria-label={layoutMode === "focus" ? "隐藏结构树" : treeCollapsed ? "展开结构树" : "收起结构树"}
                  onClick={() => {
                    if (layoutMode === "focus") setFocusPanels((p) => ({ ...p, tree: false }));
                    else setTreeCollapsed((v) => !v);
                  }}
                >
                  {layoutMode === "focus" ? "×" : treeCollapsed ? "›" : "‹"}
                </button>
              </div>
              {layoutMode === "docked" && treeCollapsed ? <span className="collapsed-label">结构</span> : (
                <StructureTreePanel
                  guide={treeGuide}
                  selectedNodeId={selectedTreeNodeId}
                  onJump={jumpToTreeItem}
                />
              )}
            </nav>
            <GraphPane
              // 布局切换会让容器宽高变化。G6 的 resize 不能重算节点坐标，
           // 直接重挂最稳：新尺寸进 render，gridLayout 才会按新画布排。
           key={`${indexRef.current?.snapshotId ?? "graph"}:${theme}:${layoutMode}`}
              selection={selection}
              transport={props.transport}
              snapshot={snapshot}
              snapshotId={indexRef.current?.snapshotId}
              store={selStore}
              level={graphLevel}
              onLevelChange={changeGraphLevel}
              hasModuleGraph={hasModuleGraph}
              projectLabel={snapshotMeta?.rootLabel}
              immersive={layoutMode === "focus"}
              viewMode={viewMode}
              onViewModeChange={setViewMode}
              onAskAboutSelection={() => {
                setChatCollapsed(false);
                setRailTab("inspect");
              }}
            />
            <div
              className={`wb-rail${layoutMode === "docked" && railCollapsed ? " collapsed" : ""}${layoutMode === "focus" && !focusPanels.rail ? " focus-hidden" : ""}`}
              data-testid="side-rail"
            >
              <button
                type="button"
                className="panel-collapse rail-toggle"
                data-testid="rail-collapse"
                aria-label={layoutMode === "focus" ? "隐藏详情" : railCollapsed ? "展开右栏" : "收起右栏"}
                onClick={() => {
                  if (layoutMode === "focus") setFocusPanels((p) => ({ ...p, rail: false }));
                  else setRailCollapsed((v) => !v);
                }}
              >
                {layoutMode === "focus" ? "×" : railCollapsed ? "‹" : "›"}
              </button>
              {layoutMode === "docked" && railCollapsed ? (
                <span className="collapsed-label">{railTab === "inspect" && selection.type !== "none" ? "检查" : "概览"}</span>
              ) : (
                <>
                  <div className="rail-tabs" role="tablist">
                    <button
                      type="button"
                      role="tab"
                      className="rail-tab"
                      aria-selected={railTab === "overview"}
                      onClick={() => setRailTab("overview")}
                    >
                      概览
                    </button>
                    <button
                      type="button"
                      role="tab"
                      className="rail-tab"
                      aria-selected={railTab === "inspect"}
                      disabled={selection.type === "none"}
                      onClick={() => setRailTab("inspect")}
                    >
                      检查
                    </button>
                  </div>
                  <div className="rail-body">
                    {railTab === "inspect" && selection.type !== "none" ? (
                      <InspectorPanel
                        selection={selection}
                        nodeContext={inspectorFull.node ?? inspectorData.node}
                        edgeEvidence={inspectorFull.edge ?? inspectorData.edge}
                        aggregateFacts={aggregateFacts}
                        onExplainClick={() => void runExplain()}
                        onJoinConversation={() => void joinConversation()}
                      />
                    ) : (
                      <div className="wb-dashboard-strip" data-testid="dashboard-strip">
                        <DashboardPanel
                          facts={dashboardFacts}
                          error={snapshotError ?? undefined}
                          hasModuleGraph={hasModuleGraph}
                          onJumpLevel={changeGraphLevel}
                          onJumpNode={jumpToSymbol}
                        />
                      </div>
                    )}
                  </div>
                </>
              )}
            </div>
          </>
        )}

        <div
          className={`chat-shell${layoutMode === "docked" && chatCollapsed ? " collapsed" : ""}${layoutMode === "focus" && !focusPanels.chat ? " focus-hidden" : ""}`}
          data-testid="chat-shell"
          style={layoutMode === "docked" && !chatCollapsed ? { width: chatWidth } : undefined}
        >
          <button
            type="button"
            className="chat-resize"
            data-testid="chat-resize"
            aria-label="拖动调整对话窗宽度"
            onPointerDown={onChatResizePointerDown}
            onMouseDown={onChatResizePointerDown}
          />
          <ChatPanel
            collapsed={layoutMode === "docked" && chatCollapsed}
            empty={!snapshot}
            onToggleCollapse={() => {
              if (layoutMode === "focus") setFocusPanels((p) => ({ ...p, chat: false }));
              else setChatCollapsed((v) => !v);
            }}
            context={convContext}
            selectionLabel={selectionHeadline(aggregateFacts, selection)}
            workingSet={workingSet}
            currentWorkingId={selectionWorkingId(selection)}
            messages={messages}
            streaming={streaming}
            available={modelAvailable}
            onSend={(text) => void sendChat(text)}
            onCancel={() => void cancelStream()}
            onNavigate={navigateFromAction}
            onRemoveWorkingSetItem={(id) => {
              const next = removeWorkingSetItem(workingSetRef.current, id);
              workingSetRef.current = next;
              setWorkingSet(next);
            }}
          />
        </div>
        {layoutMode === "focus" && (
          <div className="focus-dock" role="toolbar" aria-label="唤出面板">
            <button
              type="button"
              aria-pressed={viewMode === "galaxy"}
              onClick={() => setViewMode(viewMode === "galaxy" ? "structure" : "galaxy")}
              data-testid="dock-view"
              title={viewMode === "galaxy" ? "切回结构图" : "切到星图"}
            >
              {viewMode === "galaxy" ? "星图" : "图谱"}
            </button>
            <span className="dock-sep" aria-hidden="true" />
            <button
              type="button"
              aria-pressed={focusPanels.tree}
              onClick={() => setFocusPanels((p) => ({ ...p, tree: !p.tree }))}
              data-testid="dock-tree"
            >
              树
            </button>
            <button
              type="button"
              aria-pressed={focusPanels.rail}
              onClick={() => setFocusPanels((p) => ({ ...p, rail: !p.rail }))}
              data-testid="dock-rail"
            >
              详情
            </button>
            <button
              type="button"
              aria-pressed={focusPanels.chat}
              onClick={() => setFocusPanels((p) => ({ ...p, chat: !p.chat }))}
              data-testid="dock-chat"
            >
              对话
            </button>
            <span className="dock-sep" aria-hidden="true" />
            <button
              type="button"
              onClick={() => setLayoutMode("docked")}
              data-testid="dock-exit"
              title="回到分栏（⌘⇧F）"
            >
              退出
            </button>
            <span className="dock-hint">⌘⇧F</span>
          </div>
        )}
        {modelPoolOpen && (
          <ModelPoolPanel
            transport={props.transport}
            open
            onClose={() => setModelPoolOpen(false)}
            theme={theme}
            onThemeChange={setTheme}
            explainStyle={explainStyle}
            onExplainStyleChange={changeExplainStyle}
          />
        )}
      </div>
      <footer className="wb-status" data-testid="status-bar">
        <span className={`dot${snapshotError ? " warn" : !snapshot ? " off" : ""}`} aria-hidden="true" />
        <span>
          {analyzeState === "Running"
            ? (analyzeProgress ?? "分析中")
            : analyzeState === "starting" || analyzeState === "selecting"
              ? "准备中"
              : snapshotError
                ? "快照异常"
                : snapshot
                  ? "就绪"
                  : "空闲"}
        </span>
        {snapshot && (
          <>
            <span>{graphLevel === "module" ? "模块图" : graphLevel === "file" ? "文件图" : "符号图"}</span>
            <span>{viewMode === "galaxy" ? "星图视图" : "结构视图"}</span>
          </>
        )}
        <span className="spacer" />
        {snapshot && (
          <>
            <span>
              {snapshot.graph.summary.nodeCount} 节点 · {snapshot.graph.summary.edgeCount} 边
            </span>
            <span>解析率 <b>{Math.round((dashboardFacts?.resolutionRate ?? 0) * 100)}%</b></span>
          </>
        )}
        <span>本地 · 未联网</span>
      </footer>

      {snapshotError && (
        <div className="wb-banner" role="alert">
          <span className="wb-banner-text">{snapshotError}</span>
          <button type="button" onClick={() => setSnapshotError(null)}>知道了</button>
        </div>
      )}

      {paletteOpen && snapshot && (
        <PaletteOverlay
          nodes={snapshot.graph.nodes}
          query={paletteQuery}
          onQuery={setPaletteQuery}
          onPick={(nodeId) => {
            jumpToSymbol(nodeId);
            setPaletteOpen(false);
            setPaletteQuery("");
          }}
          onClose={() => {
            setPaletteOpen(false);
            setPaletteQuery("");
          }}
        />
      )}
    </div>
  );
}

/** ⌘K 命令面板：只做一件事——把用户送到某个符号/文件上。 */
function PaletteOverlay(props: {
  nodes: SnapshotNode[];
  query: string;
  onQuery(q: string): void;
  onPick(nodeId: string): void;
  onClose(): void;
}) {
  const q = props.query.trim().toLowerCase();
  const pool = props.nodes.filter(
    (n) => n.kind === "symbol" || n.kind === "file" || n.kind === "entry" || n.kind === "package",
  );
  const hits = (q ? pool.filter((n) => n.label.toLowerCase().includes(q) || (n.file ?? "").toLowerCase().includes(q)) : pool)
    .slice(0, 60);

  const glyph = (kind: string) =>
    kind === "file" ? "▤" : kind === "package" ? "◇" : kind === "entry" ? "▶" : "ƒ";

  return (
    <>
      <div className="palette-scrim show" onClick={props.onClose} />
      <div className="palette show" role="dialog" aria-label="搜索符号和文件">
        <div className="palette-input">
          <svg width="13" height="13" viewBox="0 0 16 16" fill="none" stroke="var(--ink-500)" strokeWidth="1.6">
            <circle cx="7" cy="7" r="4.5" /><path d="M10.5 10.5L14 14" strokeLinecap="round" />
          </svg>
          <input
            autoFocus
            value={props.query}
            onChange={(e) => props.onQuery(e.target.value)}
            placeholder="搜索符号、文件…"
            aria-label="搜索符号、文件"
            onKeyDown={(e) => {
              if (e.key === "Enter" && hits[0]) props.onPick(hits[0].id);
            }}
          />
          <kbd>esc</kbd>
        </div>
        <div className="palette-list">
          {hits.length === 0 ? (
            <div style={{ padding: 18, textAlign: "center", color: "var(--ink-300)", fontSize: 12 }}>
              没有匹配的符号
            </div>
          ) : (
            <>
              <div className="palette-group">{q ? "匹配" : "全部节点"} · {hits.length}</div>
              {hits.map((n, i) => (
                <button
                  key={n.id}
                  type="button"
                  className={`palette-item${i === 0 ? " active" : ""}`}
                  onClick={() => props.onPick(n.id)}
                >
                  <span style={{ fontFamily: "var(--mono)", fontSize: 10, color: "var(--ink-300)", width: 12 }}>
                    {glyph(n.kind)}
                  </span>
                  {n.label}
                  <span className="mono">{n.file ?? n.kind}</span>
                </button>
              ))}
            </>
          )}
        </div>
      </div>
    </>
  );
}
