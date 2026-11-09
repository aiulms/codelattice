// ChatPanel — 项目级/选择级 Chat（P0 §4.1 / B1/B2）。
//
// 返工修复：
// - evidenceRefs 和 coverage caveats 作为可点击 chips 展示
// - 清除所有 P0-A/P0-B 占位文案
import type { Claim, ConversationContext, NavigationAction } from "../types";
import type { WorkingSetItem } from "../state/working-set";
import { visibleAssistantText } from "../data/stream-consumer";

export type ChatMessage =
  | { role: "user"; text: string }
  | {
      role: "assistant";
      text: string;
      claims?: Claim[];
      navigationActions?: NavigationAction[];
      requestId?: string;
      error?: string;
    };

function notableCaveats(refs: string[]): string[] {
  return refs.filter((ref) => ref !== "coverage:project:calls" && !ref.endsWith(":calls"));
}

const CLASS_LABEL: Record<string, string> = {
  grounded_interpretation: "有依据的解释",
  hypothesis: "假设",
  unknown: "未知",
};

export function ChatPanel(props: {
  context: ConversationContext;
  selectionLabel?: string | null;
  workingSet?: WorkingSetItem[];
  currentWorkingId?: string | null;
  messages: ChatMessage[];
  streaming: boolean;
  available: boolean;
  collapsed?: boolean;
  empty?: boolean;
  onToggleCollapse?(): void;
  onSend(text: string): void;
  onCancel(): void;
  onNavigate(action: NavigationAction): void;
  onRemoveWorkingSetItem?(id: string): void;
}) {
  const { context } = props;
  const navigateEvidence = (ref: string) => {
    if (ref.startsWith("rel:")) {
      props.onNavigate({
        type: "focusRelation",
        relationKey: ref,
        snapshotId: context.snapshotId,
      });
    } else if (ref.startsWith("src:")) {
      props.onNavigate({
        type: "focusSource",
        sourceRefId: ref,
        snapshotId: context.snapshotId,
      });
    }
  };
  return (
    <section className="panel chat" data-testid="chat">
      <div className="chat-head">
        <h2>对话</h2>
        {props.onToggleCollapse && (
          <button
            type="button"
            className="icon-btn"
            style={{ width: 22, height: 22 }}
            onClick={props.onToggleCollapse}
            title={props.collapsed ? "展开对话 ⌘J" : "收起对话 ⌘J"}
            aria-label={props.collapsed ? "展开对话" : "收起对话"}
          >
            <svg width="12" height="12" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.7">
              <path d={props.collapsed ? "M10 3L5 8l5 5" : "M6 3l5 5-5 5"} strokeLinecap="round" strokeLinejoin="round" />
            </svg>
          </button>
        )}
      </div>

      <div className="chat-body">
        <p className="chat-scope" data-testid="chat-scope">
          {props.empty
            ? "打开一个项目后，就能问它结构问题了。"
            : context.stale
            ? "会话已标记 stale：snapshot 已切换，需要显式重新 pin 才能继续。"
            : props.selectionLabel
              ? <>当前选择 <b>{props.selectionLabel}</b>。发问或点「解释」会记入已讨论清单。</>
              : (props.workingSet?.length ?? 0) > 0
                ? "已讨论清单会随每轮提问发给模型；换项目会清空。"
                : context.pinnedScope
                  ? `已固定：${context.pinnedScope.type} · ${context.pinnedScope.id}`
                  : "点图上的边或节点后发问，或点「解释当前选择」。"}
        </p>

        {(props.workingSet?.length ?? 0) > 0 && (
          <div className="working-set" data-testid="working-set">
            <span className="working-set-label">已讨论 · 当前项目</span>
            {props.workingSet!.map((item) => (
              <span
                key={item.id}
                className={`working-set-chip${item.id === props.currentWorkingId ? " current" : ""}`}
                data-testid={`working-set-chip-${item.id}`}
                title={item.block}
              >
                <span className="working-set-chip-label">{item.label}</span>
                {props.onRemoveWorkingSetItem && (
                  <button
                    type="button"
                    className="working-set-remove"
                    aria-label={`从已讨论清单移除 ${item.label}`}
                    onClick={() => props.onRemoveWorkingSetItem?.(item.id)}
                  >
                    ×
                  </button>
                )}
              </span>
            ))}
          </div>
        )}

        {!props.available && (
          <p className="hint" data-testid="chat-no-model" style={{ margin: 0 }}>
            模型未配置；事实工作台仍完整可用。在顶栏模型框或「设置」里配置。
          </p>
        )}

        <div className="chat-messages" data-testid="chat-messages">
          {props.messages.length === 0 && !props.empty && (
            <p className="hint" style={{ margin: 0 }}>
              从右栏建议或「解释当前选择」开始；也可以直接问项目结构、调用链。
            </p>
          )}
          {props.messages.map((m, i) =>
            m.role === "user" ? (
              <div key={i} className="chat-msg user" data-testid="chat-msg-user">
                {m.text}
              </div>
            ) : (
              <div key={i} className="chat-msg assistant" data-testid="chat-msg-assistant">
                <div className="chat-msg-text">{visibleAssistantText(m.text)}</div>
                {m.error && <p className="error-text">{m.error}</p>}
                {m.claims && m.claims.length > 0 && (
                  <ul className="claim-list" data-testid="claim-list">
                    {m.claims.map((c) => (
                      <li key={c.id} className={`claim ${c.classification}`} data-testid={`claim-${c.id}`}>
                        <span className="claim-class">{CLASS_LABEL[c.classification] ?? c.classification}</span>
                        <span className="claim-text">{c.text}</span>
                        {c.evidenceRefs.length > 0 && (
                          <span className="evidence-refs" data-testid={`evidence-refs-${c.id}`}>
                            {c.evidenceRefs.map((ref, j) => (
                              ref.startsWith("rel:") || ref.startsWith("src:") ? (
                                <button
                                  key={j}
                                  type="button"
                                  className="chip evidence-chip"
                                  title={ref}
                                  onClick={() => navigateEvidence(ref)}
                                >
                                  {ref.slice(0, 16)}
                                </button>
                              ) : (
                                <span key={j} className="chip evidence-chip" title={ref}>
                                  {ref.slice(0, 16)}
                                </span>
                              )
                            ))}
                          </span>
                        )}
                        {notableCaveats(c.coverageCaveatRefs).length > 0 && (
                          <span className="coverage-caveats">
                            {notableCaveats(c.coverageCaveatRefs).map((ref, j) => (
                              <span key={j} className="chip caveat-chip" title={ref}>coverage: {ref.split(":").pop()?.slice(0, 12)}</span>
                            ))}
                          </span>
                        )}
                      </li>
                    ))}
                  </ul>
                )}
                {m.navigationActions && m.navigationActions.length > 0 && (
                  <div className="nav-chips" data-testid="nav-chips">
                    {m.navigationActions.map((a, j) => (
                      <button
                        key={j}
                        type="button"
                        className="chip"
                        data-testid={`nav-chip-${j}`}
                        onClick={() => props.onNavigate(a)}
                      >
                        {a.type === "focusNode" && `定位节点 ${a.nodeId.slice(0, 24)}`}
                        {a.type === "focusRelation" && `定位关系 ${a.relationKey.slice(0, 24)}`}
                        {a.type === "focusSource" && `定位源码 ${a.sourceRefId.slice(0, 24)}`}
                      </button>
                    ))}
                  </div>
                )}
              </div>
            ),
          )}
          {props.streaming && <p className="hint streaming" style={{ margin: 0 }}>正在生成…</p>}
          {props.streaming && (
            <button type="button" className="chat-cancel" onClick={props.onCancel} data-testid="chat-cancel">
              停止生成
            </button>
          )}
        </div>
      </div>

      <div className="chat-foot">
        <form
          className="chat-form"
          onSubmit={(e) => {
            e.preventDefault();
            const input = e.currentTarget.elements.namedItem("chat-input") as HTMLInputElement;
            const text = input.value.trim();
            if (text && !props.streaming) props.onSend(text);
            input.value = "";
          }}
        >
          <input
            name="chat-input"
            data-testid="chat-input"
            placeholder={props.empty ? "先选一个项目…" : "问项目结构、调用链或当前选择…"}
            disabled={!props.available || props.streaming || props.empty}
            aria-label="对话输入"
          />
          <button type="submit" disabled={!props.available || props.streaming || props.empty} aria-label="发送">
            发送
          </button>
        </form>
        <div className="composer-hint">
          {props.empty ? "分析在本机跑 · 代码不外发" : "⏎ 发送 · 只读你的快照，不外发"}
        </div>
      </div>
    </section>
  );
}
