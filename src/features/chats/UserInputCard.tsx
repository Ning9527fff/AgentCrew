import { useEffect, useState } from "react";
import Avatar from "../../components/Avatar";
import Icon from "../../components/Icon";
import { agentName, type ApprovalItem, type UserInputQuestion } from "./api";

interface Props {
  request: ApprovalItem;
  fallbackAgent: string;
  acting: boolean;
  onSubmit: (answers: Record<string, { answers: string[] }>) => void;
  onSkip: () => void;
}

export function buildUserInputPayload(
  questions: UserInputQuestion[],
  selected: Record<string, string>,
  customText: Record<string, string>,
): Record<string, { answers: string[] }> {
  const payload: Record<string, { answers: string[] }> = {};
  for (const q of questions) {
    const custom = (customText[q.id] ?? "").trim();
    const picked = (selected[q.id] ?? "").trim();
    const value = custom || picked;
    if (value) {
      payload[q.id] = { answers: [value] };
    }
  }
  return payload;
}

export default function UserInputCard({ request, fallbackAgent, acting, onSubmit, onSkip }: Props) {
  const questions = request.questions ?? [];
  const [step, setStep] = useState(0);
  const [selected, setSelected] = useState<Record<string, string>>({});
  const [customText, setCustomText] = useState<Record<string, string>>({});

  useEffect(() => {
    setStep(0);
    setSelected({});
    setCustomText({});
  }, [request.id]);

  if (!questions.length) return null;

  const safeStep = Math.min(step, questions.length - 1);
  const current = questions[safeStep];
  const options = current.options ?? [];
  const hasOptions = options.length > 0;
  const agentId = request.agent_id ?? fallbackAgent;

  function answerFor(q: UserInputQuestion) {
    const custom = (customText[q.id] ?? "").trim();
    if (custom) return custom;
    return (selected[q.id] ?? "").trim();
  }

  const answeredCount = questions.filter(q => !!answerFor(q)).length;
  const canSubmit = answeredCount > 0;

  function chooseOption(questionId: string, label: string) {
    setSelected(prev => ({ ...prev, [questionId]: label }));
    setCustomText(prev => ({ ...prev, [questionId]: "" }));
    if (questions.length > 1 && safeStep < questions.length - 1) {
      setStep(safeStep + 1);
    }
  }

  function handleSubmit() {
    if (acting) return;
    onSubmit(buildUserInputPayload(questions, selected, customText));
  }

  return (
    <div className="user-input-card" role="region" aria-label="交互式提问">
      <div className="user-input-header">
        <div className="user-input-title">
          <Avatar agent={agentId} small />
          <strong>
            {request.is_delegated ? `委派子任务 (${agentName(agentId)})` : agentName(agentId)} 需要你确认
          </strong>
          {questions.length > 1 && (
            <span className="user-input-progress">
              {answeredCount}/{questions.length}
            </span>
          )}
        </div>
        {questions.length > 1 && (
          <div className="user-input-tabs" role="tablist" aria-label="问题列表">
            {questions.map((q, idx) => {
              const done = !!answerFor(q);
              return (
                <button
                  key={q.id}
                  type="button"
                  role="tab"
                  aria-selected={idx === safeStep}
                  className={`user-input-tab ${idx === safeStep ? "active" : ""} ${done ? "done" : ""}`}
                  onClick={() => setStep(idx)}
                >
                  <span>{q.header || `问题 ${idx + 1}`}</span>
                  {done && <Icon name="check" size={11} />}
                </button>
              );
            })}
          </div>
        )}
      </div>

      <div className="user-input-body">
        <div className="user-input-question">
          {current.header && questions.length === 1 && (
            <span className="user-input-badge">{current.header}</span>
          )}
          <p>{current.question}</p>
        </div>

        {hasOptions && (
          <div className="user-input-options" role="radiogroup" aria-label={current.question}>
            {options.map((opt, idx) => {
              const isSelected = !(customText[current.id] ?? "").trim() && selected[current.id] === opt.label;
              return (
                <button
                  key={opt.label}
                  type="button"
                  role="radio"
                  aria-checked={isSelected}
                  disabled={acting}
                  className={`user-input-option ${isSelected ? "selected" : ""}`}
                  onClick={() => chooseOption(current.id, opt.label)}
                >
                  <span className="user-input-option-key">{idx + 1}</span>
                  <span className="user-input-option-content">
                    <strong>{opt.label}</strong>
                    {opt.description && <small>{opt.description}</small>}
                  </span>
                  {isSelected && (
                    <span className="user-input-option-check">
                      <Icon name="check" size={14} />
                    </span>
                  )}
                </button>
              );
            })}
          </div>
        )}

        <div className="user-input-custom">
          <input
            type={current.isSecret ? "password" : "text"}
            value={customText[current.id] ?? ""}
            disabled={acting}
            placeholder={hasOptions ? "或输入其他自定义回答…" : "输入你的回答…"}
            aria-label={hasOptions ? "自定义回答" : current.question}
            onChange={e => {
              const value = e.target.value;
              setCustomText(prev => ({ ...prev, [current.id]: value }));
              if (value.trim()) {
                setSelected(prev => ({ ...prev, [current.id]: "" }));
              }
            }}
            onKeyDown={e => {
              if (e.nativeEvent.isComposing) return;
              if (e.key === "Enter" && !e.shiftKey) {
                e.preventDefault();
                if (questions.length > 1 && safeStep < questions.length - 1) {
                  setStep(safeStep + 1);
                } else if (canSubmit) {
                  handleSubmit();
                }
              }
            }}
          />
        </div>
      </div>

      <div className="user-input-footer">
        <div className="user-input-nav">
          {questions.length > 1 ? (
            <>
              <button
                type="button"
                className="queue-header-btn"
                disabled={acting || safeStep === 0}
                onClick={() => setStep(s => Math.max(0, s - 1))}
              >
                上一题
              </button>
              <button
                type="button"
                className="queue-header-btn"
                disabled={acting || safeStep >= questions.length - 1}
                onClick={() => setStep(s => Math.min(questions.length - 1, s + 1))}
              >
                下一题
              </button>
            </>
          ) : (
            <span className="user-input-hint">选择后提交，Agent 将在当前轮继续执行</span>
          )}
        </div>
        <div className="user-input-actions">
          <button
            type="button"
            className="queue-header-btn"
            disabled={acting}
            onClick={onSkip}
            title="跳过提问，让 Agent 自行决定继续"
          >
            跳过
          </button>
          <button
            type="button"
            className="user-input-submit"
            disabled={acting || !canSubmit}
            onClick={handleSubmit}
          >
            <Icon name="enter" size={12} />
            <span>提交回答</span>
          </button>
        </div>
      </div>
    </div>
  );
}
