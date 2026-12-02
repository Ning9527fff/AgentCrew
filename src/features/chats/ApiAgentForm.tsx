import { useEffect, useState } from "react";
import {
  createApiAgent,
  desktop,
  getApiAgentConfig,
  testApiAgent,
  updateApiAgent,
} from "./api";

interface Preset {
  id: string;
  label: string;
  name: string;
  protocol: "openai-chat" | "anthropic";
  baseUrl: string;
}

const PRESETS: Preset[] = [
  {
    id: "openai",
    label: "OpenAI",
    name: "OpenAI API",
    protocol: "openai-chat",
    baseUrl: "https://api.openai.com/v1",
  },
  {
    id: "deepseek",
    label: "DeepSeek",
    name: "DeepSeek API",
    protocol: "openai-chat",
    baseUrl: "https://api.deepseek.com/v1",
  },
  {
    id: "openrouter",
    label: "OpenRouter",
    name: "OpenRouter",
    protocol: "openai-chat",
    baseUrl: "https://openrouter.ai/api/v1",
  },
  {
    id: "siliconflow",
    label: "硅基流动",
    name: "硅基流动",
    protocol: "openai-chat",
    baseUrl: "https://api.siliconflow.cn/v1",
  },
  {
    id: "anthropic",
    label: "Anthropic",
    name: "Claude API",
    protocol: "anthropic",
    baseUrl: "https://api.anthropic.com",
  },
  {
    id: "ollama",
    label: "Ollama 本地",
    name: "Ollama 本地",
    protocol: "openai-chat",
    baseUrl: "http://127.0.0.1:11434/v1",
  },
  {
    id: "custom",
    label: "自定义",
    name: "",
    protocol: "openai-chat",
    baseUrl: "",
  },
];

export default function ApiAgentForm({
  editingAgentId,
  onSaved,
  onCancel,
}: {
  editingAgentId?: string | null;
  onSaved: (agentId: string, isEdit: boolean) => void;
  onCancel?: () => void;
}) {
  const isEdit = !!editingAgentId;
  const [preset, setPreset] = useState<string>("openai");
  const [displayName, setDisplayName] = useState("OpenAI API");
  const [protocol, setProtocol] = useState<"openai-chat" | "anthropic">("openai-chat");
  const [baseUrl, setBaseUrl] = useState("https://api.openai.com/v1");
  const [apiKey, setApiKey] = useState("");
  const [apiKeyHint, setApiKeyHint] = useState("");
  const [showKey, setShowKey] = useState(false);
  const [defaultModel, setDefaultModel] = useState("");
  const [models, setModels] = useState<string[]>([]);
  const [hasTested, setHasTested] = useState(false);
  const [systemPrompt, setSystemPrompt] = useState("");
  const [temperature, setTemperature] = useState("");
  const [maxContextTokens, setMaxContextTokens] = useState("128000");

  const [loadingConfig, setLoadingConfig] = useState(false);
  const [testing, setTesting] = useState(false);
  const [testStatus, setTestStatus] = useState<{ ok: boolean; text: string } | null>(null);
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState("");

  useEffect(() => {
    if (!editingAgentId || !desktop) return;
    let active = true;
    setLoadingConfig(true);
    setError("");
    void getApiAgentConfig(editingAgentId)
      .then(cfg => {
        if (!active) return;
        setPreset("custom");
        setDisplayName(cfg.display_name);
        setProtocol(cfg.protocol === "anthropic" ? "anthropic" : "openai-chat");
        setBaseUrl(cfg.base_url);
        setApiKey("");
        setApiKeyHint(cfg.api_key_hint);
        setDefaultModel(cfg.default_model);
        setModels(cfg.models ?? []);
        setHasTested(true);
        setSystemPrompt(cfg.system_prompt ?? "");
        setTemperature(cfg.temperature != null ? String(cfg.temperature) : "");
        setMaxContextTokens(String(cfg.max_context_tokens || 128000));
      })
      .catch(err => {
        if (active) setError(`读取 API 配置失败：${String(err)}`);
      })
      .finally(() => {
        if (active) setLoadingConfig(false);
      });
    return () => {
      active = false;
    };
  }, [editingAgentId]);

  function applyPreset(p: Preset) {
    setPreset(p.id);
    if (p.name) setDisplayName(p.name);
    setProtocol(p.protocol);
    setBaseUrl(p.baseUrl);
    setDefaultModel("");
    setModels([]);
    setHasTested(false);
    setTestStatus(null);
    setError("");
  }

  async function handleTest() {
    if (!baseUrl.trim()) {
      setError("请先填写 Base URL。");
      return;
    }
    setTesting(true);
    setError("");
    setTestStatus(null);
    try {
      const res = await testApiAgent({
        protocol,
        baseUrl: baseUrl.trim(),
        apiKey: apiKey.trim(),
      });
      setModels(res.models);
      setHasTested(true);
      if (res.models.length > 0 && (!defaultModel.trim() || !res.models.includes(defaultModel.trim()))) {
        setDefaultModel(res.models[0]);
      }
      setTestStatus({
        ok: true,
        text: res.models.length
          ? `连接成功 · ${res.latency_ms}ms · 拉取到 ${res.models.length} 个模型`
          : `连接成功 · ${res.latency_ms}ms（未返回模型列表，请手动填写）`,
      });
    } catch (cause) {
      setTestStatus({ ok: false, text: String(cause) });
    } finally {
      setTesting(false);
    }
  }

  async function handleSubmit(event: React.FormEvent) {
    event.preventDefault();
    if (!displayName.trim()) {
      setError("请填写显示名称。");
      return;
    }
    if (!baseUrl.trim()) {
      setError("请填写 Base URL。");
      return;
    }
    if (!defaultModel.trim()) {
      setError("请先测试连接并选择要使用的模型。");
      return;
    }
    const parsedTemp = temperature.trim() === "" ? null : Number(temperature);
    if (parsedTemp !== null && (Number.isNaN(parsedTemp) || parsedTemp < 0 || parsedTemp > 2)) {
      setError("Temperature 需在 0 到 2 之间。");
      return;
    }
    const parsedCtx = maxContextTokens.trim() === "" ? 128000 : Number(maxContextTokens);
    if (Number.isNaN(parsedCtx) || parsedCtx < 2048) {
      setError("上下文窗口估算请填写不小于 2048 的数字。");
      return;
    }

    setSaving(true);
    setError("");
    try {
      const payload = {
        display_name: displayName.trim(),
        protocol,
        base_url: baseUrl.trim(),
        api_key: apiKey.trim() || undefined,
        clear_api_key: false,
        default_model: defaultModel.trim(),
        models: models.length ? models : [defaultModel.trim()],
        system_prompt: systemPrompt.trim(),
        temperature: parsedTemp,
        max_context_tokens: Math.round(parsedCtx),
      };
      const result = isEdit && editingAgentId
        ? await updateApiAgent(editingAgentId, payload)
        : await createApiAgent(payload);
      onSaved(result.agent_id, isEdit);
    } catch (cause) {
      setError(String(cause));
    } finally {
      setSaving(false);
    }
  }

  if (loadingConfig) {
    return <p className="dialog-intro">正在加载 API 成员配置…</p>;
  }

  const showModelSelector = isEdit || hasTested;

  return (
    <form className="api-agent-form" onSubmit={e => void handleSubmit(e)}>
      <p className="dialog-intro api-form-intro">
        接入 OpenAI 兼容或 Anthropic 接口作为纯对话与评审成员，参与私聊、群聊与知识库问答。
      </p>

      {!isEdit && (
        <div className="preset-row" role="group" aria-label="快速预设">
          <span className="preset-label">快速预设</span>
          {PRESETS.map(p => (
            <button
              key={p.id}
              type="button"
              className={`preset-chip ${preset === p.id ? "active" : ""}`}
              onClick={() => applyPreset(p)}
            >
              {p.label}
            </button>
          ))}
        </div>
      )}

      <div className="api-field-row">
        <div>
          <label className="field-label" htmlFor="api-display-name">
            显示名称 <span>必填</span>
          </label>
          <input
            id="api-display-name"
            className="text-input"
            maxLength={40}
            value={displayName}
            onChange={e => setDisplayName(e.target.value)}
            placeholder="如：DeepSeek 评审员"
            autoFocus={!isEdit}
          />
        </div>
        <div>
          <label className="field-label" htmlFor="api-protocol">
            接口协议
          </label>
          <select
            id="api-protocol"
            className="text-input api-select"
            value={protocol}
            onChange={e => {
              setProtocol(e.target.value === "anthropic" ? "anthropic" : "openai-chat");
              if (!isEdit) {
                setHasTested(false);
                setModels([]);
                setDefaultModel("");
                setTestStatus(null);
              }
            }}
          >
            <option value="openai-chat">OpenAI 兼容</option>
            <option value="anthropic">Anthropic</option>
          </select>
        </div>
      </div>

      <div className="api-field-group">
        <label className="field-label" htmlFor="api-base-url">
          Base URL <span>不含具体路径</span>
        </label>
        <input
          id="api-base-url"
          className="text-input"
          value={baseUrl}
          onChange={e => {
            setBaseUrl(e.target.value);
            if (!isEdit && hasTested) {
              setHasTested(false);
              setModels([]);
              setDefaultModel("");
              setTestStatus(null);
            }
          }}
          placeholder="https://api.openai.com/v1"
        />
      </div>

      <div className="api-field-group">
        <label className="field-label" htmlFor="api-key">
          API Key{" "}
          <span>
            {isEdit && apiKeyHint
              ? `当前：${apiKeyHint}（留空保持不变）`
              : "支持 $ENV_VAR（Ollama 可留空）"}
          </span>
        </label>
        <div className="api-input-with-action">
          <input
            id="api-key"
            type={showKey ? "text" : "password"}
            className="text-input"
            value={apiKey}
            onChange={e => setApiKey(e.target.value)}
            placeholder={isEdit ? "留空则保留原密钥，或输入新密钥 / $ENV_VAR" : "sk-... 或 $OPENAI_API_KEY"}
          />
          <button
            type="button"
            className="api-input-eye"
            title={showKey ? "隐藏密钥" : "显示密钥"}
            onClick={() => setShowKey(v => !v)}
          >
            {showKey ? "隐" : "显"}
          </button>
        </div>
      </div>

      <div className="api-model-box">
        <div className="api-model-box-head">
          <span className={`api-model-status ${testStatus ? (testStatus.ok ? "ok" : "err") : ""}`}>
            {testStatus
              ? testStatus.text
              : isEdit && models.length > 0
                ? `已配置 ${models.length} 个可用模型`
                : "请先测试连接以拉取可选模型"}
          </span>
          <button
            type="button"
            className="outline-button small"
            disabled={testing || !desktop}
            onClick={() => void handleTest()}
          >
            {testing ? "正在连接…" : showModelSelector ? "重新拉取模型" : "测试连接并拉取模型"}
          </button>
        </div>

        {showModelSelector && (
          <>
            {models.length > 0 && (
              <div className="api-model-pills" role="group" aria-label="拉取到的模型">
                {models.slice(0, 24).map(m => (
                  <button
                    key={m}
                    type="button"
                    className={`api-model-pill ${defaultModel.trim() === m ? "selected" : ""}`}
                    onClick={() => setDefaultModel(m)}
                  >
                    {m}
                  </button>
                ))}
              </div>
            )}

            <div className="api-default-model-row">
              <label className="field-label" htmlFor="api-default-model">
                默认模型 ID <span>{models.length > 0 ? "可点选上方模型或手动调整" : "请手动填写模型 ID"}</span>
              </label>
              <input
                id="api-default-model"
                className="text-input api-mono-input"
                value={defaultModel}
                onChange={e => setDefaultModel(e.target.value)}
                placeholder="例如：gpt-4.1 / deepseek-reasoner"
              />
            </div>
          </>
        )}
      </div>

      <details className="runtime-details api-advanced-details">
        <summary>高级配置（System Prompt / 采样温度）</summary>
        <div className="api-advanced-body">
          <div className="api-field-group">
            <label className="field-label" htmlFor="api-system-prompt">
              角色提示词 (System Prompt) <span>可选</span>
            </label>
            <textarea
              id="api-system-prompt"
              className="text-input api-textarea"
              value={systemPrompt}
              onChange={e => setSystemPrompt(e.target.value)}
              placeholder="例如：你是一名严格的代码审阅者，重点指出边界条件、并发风险和性能瓶颈，回复保持简洁。"
            />
          </div>
          <div className="api-field-row">
            <div>
              <label className="field-label" htmlFor="api-temp">
                Temperature <span>留空用服务端默认</span>
              </label>
              <input
                id="api-temp"
                type="number"
                step="0.1"
                min="0"
                max="2"
                className="text-input"
                value={temperature}
                onChange={e => setTemperature(e.target.value)}
                placeholder="0.7"
              />
            </div>
            <div>
              <label className="field-label" htmlFor="api-max-ctx">
                上下文窗口估算 <span>用于进度条</span>
              </label>
              <input
                id="api-max-ctx"
                type="number"
                className="text-input"
                value={maxContextTokens}
                onChange={e => setMaxContextTokens(e.target.value)}
                placeholder="128000"
              />
            </div>
          </div>
        </div>
      </details>

      {error && <p role="alert" className="inline-error">{error}</p>}

      <div className="dialog-footer">
        <span>{isEdit ? "API Key 留空则保持原有密钥不变" : "密钥仅保存在本机数据库，支持 $ENV_VAR"}</span>
        <div className="pairing-actions">
          {onCancel && (
            <button type="button" className="outline-button" disabled={saving} onClick={onCancel}>
              取消
            </button>
          )}
          <button
            type="submit"
            className="primary"
            disabled={saving || !desktop || !defaultModel.trim()}
          >
            {saving ? "正在保存…" : isEdit ? "保存修改" : "添加到工作台"}
          </button>
        </div>
      </div>
    </form>
  );
}
