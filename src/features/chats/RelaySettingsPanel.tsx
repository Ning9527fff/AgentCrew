import { useEffect, useMemo, useState } from "react";
import Avatar from "../../components/Avatar";
import Icon from "../../components/Icon";
import { desktop, getGroups, type Agent, type Group, type Probe } from "./api";
import { useCopyToClipboard } from "./clipboard";
import {
  buildExposedSpecs,
  createRelayRoom,
  DEFAULT_RELAY_SERVER_URL,
  defaultCapsForAgent,
  getRelayGroupStatus,
  joinRelayRoom,
  listRelayAccounts,
  loginRelayAccount,
  logoutRelayAccount,
  registerRelayAccount,
  RELAY_AVAILABILITY_MAP,
  RELAY_CAPABILITIES,
  RELAY_CAPABILITY_LABELS,
  RELAY_ROOM_MODE_LABELS,
  specsToSelection,
  subscribeRelayStatus,
  updateRelayRoomAgents,
  type AgentCapSelection,
  type RelayAccountView,
  type RelayRoomMode,
  type SharedGroupStatus,
} from "./relayApi";

interface Props {
  agents: Agent[];
  probes: Record<string, Probe>;
  onError: (message: string) => void;
}

type AuthFormMode = "login" | "register";
type RoomFormTab = "create" | "join";

const AUTH_BUTTON_LABELS: Record<AuthFormMode, { idle: string; busy: string }> = {
  login: { idle: "登录 Relay", busy: "正在登录…" },
  register: { idle: "注册并登录", busy: "正在注册…" },
};

const ROOM_BUTTON_LABELS: Record<RoomFormTab, { idle: string; busy: string }> = {
  create: { idle: "创建并绑定房间", busy: "正在同步…" },
  join: { idle: "加入并绑定房间", busy: "正在同步…" },
};

interface AgentExposureSelectorProps {
  eligibleAgents: Agent[];
  selection: AgentCapSelection;
  handleHint?: string;
  disabled?: boolean;
  onChange: (next: AgentCapSelection) => void;
}

function AgentExposureSelector({
  eligibleAgents,
  selection,
  handleHint,
  disabled = false,
  onChange,
}: AgentExposureSelectorProps) {
  if (eligibleAgents.length === 0) {
    return (
      <p className="field-help" style={{ margin: "6px 0 0" }}>
        本机暂无已启用的 Agent，请先在「成员与接入」中启用至少一位 Agent。
      </p>
    );
  }

  function toggleAgent(agent: Agent, checked: boolean) {
    const next = { ...selection };
    if (checked) {
      next[agent.id] = next[agent.id]?.length ? next[agent.id] : defaultCapsForAgent(agent);
    } else {
      delete next[agent.id];
    }
    onChange(next);
  }

  function toggleCapability(agent: Agent, cap: string, checked: boolean) {
    const current = selection[agent.id] ?? [];
    const updated = checked
      ? [...new Set([...current, cap])]
      : current.filter(item => item !== cap);
    const next = { ...selection };
    if (updated.length === 0) {
      delete next[agent.id];
    } else {
      next[agent.id] = RELAY_CAPABILITIES.filter(item => updated.includes(item));
    }
    onChange(next);
  }

  return (
    <div
      className="relay-agent-exposure-list"
      role="group"
      aria-label="勾选暴露到本房间的本机 Agent 与能力"
      style={{ display: "flex", flexDirection: "column", gap: 8, marginTop: 6 }}
    >
      {eligibleAgents.map(agent => {
        const selectedCaps = selection[agent.id] ?? [];
        const isChecked = selectedCaps.length > 0;
        const addressText = `@${handleHint || "handle"}/${agent.id}`;
        return (
          <div
            key={agent.id}
            className={`relay-agent-exposure-item${isChecked ? " active" : ""}`}
            style={{
              padding: "10px 12px",
              borderRadius: 8,
              border: `1px solid ${isChecked ? "var(--accent-line)" : "var(--line)"}`,
              background: isChecked ? "var(--accent-soft)" : "var(--surface)",
              display: "flex",
              flexDirection: "column",
              gap: 8,
            }}
          >
            <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8, flexWrap: "wrap" }}>
              <label style={{ display: "inline-flex", alignItems: "center", gap: 8, cursor: disabled ? "default" : "pointer" }}>
                <input
                  type="checkbox"
                  checked={isChecked}
                  disabled={disabled}
                  aria-label={`在本房间暴露 ${agent.name}`}
                  onChange={event => toggleAgent(agent, event.target.checked)}
                />
                <Avatar agent={agent.id} small />
                <strong>{agent.name}</strong>
                <code style={{ fontSize: 12, color: "var(--muted)" }}>{addressText}</code>
              </label>
              <span style={{ fontSize: 12, color: "var(--muted)" }}>{agent.provider_kind}</span>
            </div>

            <div style={{ display: "flex", alignItems: "center", gap: 10, flexWrap: "wrap", paddingLeft: 24 }}>
              {RELAY_CAPABILITIES.map(cap => {
                const capChecked = selectedCaps.includes(cap);
                return (
                  <label
                    key={cap}
                    style={{
                      display: "inline-flex",
                      alignItems: "center",
                      gap: 4,
                      fontSize: 12,
                      color: capChecked ? "var(--text)" : "var(--muted)",
                      cursor: disabled ? "default" : "pointer",
                    }}
                  >
                    <input
                      type="checkbox"
                      checked={capChecked}
                      disabled={disabled}
                      aria-label={`${agent.name} 允许${RELAY_CAPABILITY_LABELS[cap]}`}
                      onChange={event => toggleCapability(agent, cap, event.target.checked)}
                    />
                    <span>{RELAY_CAPABILITY_LABELS[cap]}</span>
                  </label>
                );
              })}
            </div>
          </div>
        );
      })}
    </div>
  );
}

interface BoundRoomCardProps {
  room: SharedGroupStatus;
  groupName: string;
  eligibleAgents: Agent[];
  probes: Record<string, Probe>;
  handleHint?: string;
  onSaved: (updated: SharedGroupStatus) => void;
  onError: (message: string) => void;
}

function BoundRoomCard({
  room,
  groupName,
  eligibleAgents,
  probes,
  handleHint,
  onSaved,
  onError,
}: BoundRoomCardProps) {
  const [selection, setSelection] = useState<AgentCapSelection>(() =>
    specsToSelection(room.exposed_agents),
  );
  const [saving, setSaving] = useState(false);
  const [savedNotice, setSavedNotice] = useState(false);
  const { copied, copy } = useCopyToClipboard({
    onError: () => onError("复制邀请码失败，请手动选中复制。"),
  });

  const exposedKey = useMemo(
    () => JSON.stringify(room.exposed_agents),
    [room.exposed_agents],
  );

  useEffect(() => {
    setSelection(specsToSelection(room.exposed_agents));
  }, [exposedKey]);

  async function handleSaveAgents() {
    setSaving(true);
    setSavedNotice(false);
    try {
      const specs = buildExposedSpecs(selection, eligibleAgents, probes);
      const updated = await updateRelayRoomAgents(room.group_id, specs);
      onSaved(updated);
      setSavedNotice(true);
    } catch (cause) {
      onError(String(cause));
    } finally {
      setSaving(false);
    }
  }

  const modeLabel = RELAY_ROOM_MODE_LABELS[room.room_mode] ?? room.room_mode;

  return (
    <div
      className="relay-bound-room-card"
      style={{
        padding: 14,
        borderRadius: 10,
        border: "1px solid var(--line)",
        background: "var(--surface)",
        display: "flex",
        flexDirection: "column",
        gap: 10,
      }}
    >
      <div style={{ display: "flex", alignItems: "flex-start", justifyContent: "space-between", gap: 10, flexWrap: "wrap" }}>
        <div>
          <div style={{ display: "flex", alignItems: "center", gap: 8, flexWrap: "wrap" }}>
            <strong style={{ fontSize: 14 }}>{room.room_name}</strong>
            <span className="provider-cap-pill">{modeLabel}</span>
            <span className="provider-cap-pill">
              {room.is_creator ? "创建者" : `成员 · 创建者 @${room.creator_handle}`}
            </span>
          </div>
          <p className="field-help" style={{ margin: "4px 0 0" }}>
            本地协作群：{groupName} · RoomID：<code>{room.room_id}</code> · 服务：{room.server_url}
          </p>
        </div>

        <div style={{ display: "flex", alignItems: "center", gap: 6 }}>
          <code
            style={{
              padding: "4px 8px",
              borderRadius: 6,
              border: "1px solid var(--line)",
              fontSize: 12,
            }}
          >
            邀请码 {room.invite_code}
          </code>
          <button
            type="button"
            className="outline-button"
            aria-label={`复制房间 ${room.room_name} 的邀请码`}
            onClick={() => void copy(room.invite_code)}
          >
            <Icon name={copied ? "check" : "copy"} size={14} />
            <span>{copied ? "已复制" : "复制邀请码"}</span>
          </button>
        </div>
      </div>

      {room.peers.length > 0 && (
        <div>
          <span style={{ fontSize: 12, color: "var(--muted)" }}>
            房间内已挂载 Agent（{room.peers.length}）：
          </span>
          <div className="provider-caps" style={{ marginTop: 6 }}>
            {room.peers.map(peer => {
              const avail = RELAY_AVAILABILITY_MAP[peer.availability] ?? {
                label: peer.availability,
                ready: false,
              };
              const capsText = peer.capabilities
                .map(cap => RELAY_CAPABILITY_LABELS[cap] ?? cap)
                .join("/");
              return (
                <span className="provider-cap-pill" key={peer.address}>
                  {peer.address} · {avail.label}
                  {capsText ? ` [${capsText}]` : ""}
                </span>
              );
            })}
          </div>
        </div>
      )}

      <div>
        <span style={{ fontSize: 12, fontWeight: 600 }}>本机暴露到该房间的 Agent 与能力</span>
        <AgentExposureSelector
          eligibleAgents={eligibleAgents}
          selection={selection}
          handleHint={handleHint}
          disabled={saving || !desktop}
          onChange={next => {
            setSavedNotice(false);
            setSelection(next);
          }}
        />
      </div>

      <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8 }}>
        <span className="field-help" style={{ margin: 0 }}>
          {savedNotice ? "已同步更新该房间的 Agent 暴露配置。" : "不同协作房间的暴露列表与能力互不影响。"}
        </span>
        <button
          type="button"
          className="primary"
          disabled={saving || !desktop}
          aria-label={`保存房间 ${room.room_name} 的暴露配置`}
          onClick={() => void handleSaveAgents()}
        >
          {saving ? "保存中…" : "保存房间配置"}
        </button>
      </div>
    </div>
  );
}

export default function RelaySettingsPanel({ agents, probes, onError }: Props) {
  const [accounts, setAccounts] = useState<RelayAccountView[]>([]);
  const [groups, setGroups] = useState<Group[]>([]);
  const [boundRooms, setBoundRooms] = useState<SharedGroupStatus[]>([]);
  const [loading, setLoading] = useState(true);

  const [serverUrl, setServerUrl] = useState(DEFAULT_RELAY_SERVER_URL);
  const [authMode, setAuthMode] = useState<AuthFormMode>("login");
  const [handle, setHandle] = useState("");
  const [displayName, setDisplayName] = useState("");
  const [password, setPassword] = useState("");
  const [authBusy, setAuthBusy] = useState(false);

  const [roomTab, setRoomTab] = useState<RoomFormTab>("create");
  const [newRoomName, setNewRoomName] = useState("");
  const [newRoomMode, setNewRoomMode] = useState<RelayRoomMode>("collaboration");
  const [inviteCodeInput, setInviteCodeInput] = useState("");
  const [targetLocalGroupId, setTargetLocalGroupId] = useState("");
  const [draftSelection, setDraftSelection] = useState<AgentCapSelection>({});
  const [roomBusy, setRoomBusy] = useState(false);
  const [notice, setNotice] = useState<string | null>(null);

  const eligibleAgents = useMemo(
    () => agents.filter(a => a.enabled && a.registration_state === "active"),
    [agents],
  );

  async function reloadRelayState(applyDefaultUrl = false) {
    const [nextAccounts, nextGroups] = await Promise.all([
      listRelayAccounts(),
      getGroups(),
    ]);
    const roomStatuses = await Promise.all(
      nextGroups.map(group => getRelayGroupStatus(group.id).catch(() => null)),
    );
    return {
      nextAccounts,
      nextGroups,
      nextBoundRooms: roomStatuses.filter((item): item is SharedGroupStatus => item !== null),
      preferredAccount: nextAccounts.find(item => item.active) ?? nextAccounts[0] ?? null,
      applyDefaultUrl,
    };
  }

  useEffect(() => {
    let active = true;
    setLoading(true);
    void reloadRelayState(true)
      .then(res => {
        if (!active) return;
        setAccounts(res.nextAccounts);
        setGroups(res.nextGroups);
        setBoundRooms(res.nextBoundRooms);
        if (res.applyDefaultUrl && res.preferredAccount) {
          setServerUrl(res.preferredAccount.server_url);
          if (!res.preferredAccount.active) {
            setHandle(res.preferredAccount.handle);
          }
        }
      })
      .catch(cause => {
        if (active) onError(String(cause));
      })
      .finally(() => {
        if (active) setLoading(false);
      });

    const unsubscribe = subscribeRelayStatus(() => {
      void reloadRelayState(false)
        .then(res => {
          if (!active) return;
          setAccounts(res.nextAccounts);
          setGroups(res.nextGroups);
          setBoundRooms(res.nextBoundRooms);
        })
        .catch(() => {});
    });

    return () => {
      active = false;
      unsubscribe();
    };
  }, []);

  const effectiveServerUrl = (serverUrl.trim() || DEFAULT_RELAY_SERVER_URL).replace(/\/+$/, "");
  const activeAccount = useMemo(
    () => accounts.find(acc => acc.server_url === effectiveServerUrl && acc.active) ?? null,
    [accounts, effectiveServerUrl],
  );

  const boundGroupIds = useMemo(
    () => new Set(boundRooms.map(item => item.group_id)),
    [boundRooms],
  );
  const unboundGroups = useMemo(
    () => groups.filter(group => !boundGroupIds.has(group.id)),
    [groups, boundGroupIds],
  );
  const groupNameMap = useMemo(
    () => new Map(groups.map(group => [group.id, group.name])),
    [groups],
  );

  async function handleSubmitAuth() {
    setAuthBusy(true);
    setNotice(null);
    try {
      const saved =
        authMode === "register"
          ? await registerRelayAccount({
              serverUrl: effectiveServerUrl,
              handle,
              displayName,
              password,
            })
          : await loginRelayAccount({
              serverUrl: effectiveServerUrl,
              handle,
              password,
            });
      setPassword("");
      setServerUrl(saved.server_url);
      setNotice(`已登录 @${saved.handle}（${saved.server_url}）。`);
      const res = await reloadRelayState(false);
      setAccounts(res.nextAccounts);
      setGroups(res.nextGroups);
      setBoundRooms(res.nextBoundRooms);
    } catch (cause) {
      onError(String(cause));
    } finally {
      setAuthBusy(false);
    }
  }

  async function handleLogout(url: string) {
    setAuthBusy(true);
    setNotice(null);
    try {
      await logoutRelayAccount(url);
      setNotice(`已退出 ${url} 的登录会话。`);
      const res = await reloadRelayState(false);
      setAccounts(res.nextAccounts);
      setBoundRooms(res.nextBoundRooms);
    } catch (cause) {
      onError(String(cause));
    } finally {
      setAuthBusy(false);
    }
  }

  async function handleSubmitRoom() {
    setRoomBusy(true);
    setNotice(null);
    try {
      const specs = buildExposedSpecs(draftSelection, eligibleAgents, probes);
      const localGroupId = targetLocalGroupId.trim() || null;
      const status =
        roomTab === "create"
          ? await createRelayRoom({
              serverUrl: effectiveServerUrl,
              name: newRoomName,
              mode: newRoomMode,
              localGroupId,
              exposedAgents: specs,
            })
          : await joinRelayRoom({
              serverUrl: effectiveServerUrl,
              inviteCode: inviteCodeInput,
              localGroupId,
              exposedAgents: specs,
            });
      setNewRoomName("");
      setInviteCodeInput("");
      setTargetLocalGroupId("");
      setNotice(
        roomTab === "create"
          ? `已创建房间「${status.room_name}」（邀请码 ${status.invite_code}）。`
          : `已加入房间「${status.room_name}」。`,
      );
      const res = await reloadRelayState(false);
      setAccounts(res.nextAccounts);
      setGroups(res.nextGroups);
      setBoundRooms(res.nextBoundRooms);
    } catch (cause) {
      onError(String(cause));
    } finally {
      setRoomBusy(false);
    }
  }

  const authButtons = AUTH_BUTTON_LABELS[authMode];
  const roomButtons = ROOM_BUTTON_LABELS[roomTab];

  return (
    <div className="relay-settings-pane" style={{ display: "flex", flexDirection: "column", gap: 16 }}>
      <p className="dialog-intro settings-pane-intro" style={{ margin: 0 }}>
        连接独立运行的 <code>agentcrew-relay</code> 服务，登录账号后可创建或凭邀请码加入多个相互隔离的协作房间，并按房间独立勾选暴露本机 Agent 及其允许的能力标签（原厂登录凭据与 API Key 永不离开本机）。
      </p>

      {!desktop && (
        <p className="field-help" style={{ margin: 0 }}>
          当前为浏览器预览模式；连接独立 Relay 服务与房间绑定请在桌面版中使用。
        </p>
      )}

      {notice && (
        <p className="field-help" style={{ margin: 0, color: "var(--accent)" }} role="status">
          {notice}
        </p>
      )}

      <div
        className="relay-account-card"
        style={{
          padding: 16,
          borderRadius: 10,
          border: "1px solid var(--line)",
          display: "flex",
          flexDirection: "column",
          gap: 12,
        }}
      >
        <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8, flexWrap: "wrap" }}>
          <strong style={{ fontSize: 15 }}>1. Relay 服务与账号认证</strong>
          {accounts.length > 0 && (
            <div style={{ display: "flex", alignItems: "center", gap: 6, flexWrap: "wrap" }}>
              {accounts.map(acc => (
                <button
                  key={`${acc.server_url}:${acc.handle}`}
                  type="button"
                  className="outline-button"
                  aria-label={`切换到 ${acc.server_url} 的 @${acc.handle}`}
                  onClick={() => {
                    setServerUrl(acc.server_url);
                    setHandle(acc.handle);
                  }}
                >
                  <span>@{acc.handle}</span>
                  <small style={{ color: acc.active ? "var(--ok)" : "var(--muted)" }}>
                    {acc.active ? "已登录" : "已退出"}
                  </small>
                </button>
              ))}
            </div>
          )}
        </div>

        <div>
          <label className="field-label" htmlFor="relay-server-url">Relay Server 地址</label>
          <input
            id="relay-server-url"
            className="text-input"
            value={serverUrl}
            onChange={event => setServerUrl(event.target.value)}
            placeholder={DEFAULT_RELAY_SERVER_URL}
          />
        </div>

        {activeAccount ? (
          <div
            style={{
              padding: "10px 12px",
              borderRadius: 8,
              border: "1px solid var(--accent-line)",
              background: "var(--accent-soft)",
              display: "flex",
              alignItems: "center",
              justifyContent: "space-between",
              gap: 10,
              flexWrap: "wrap",
            }}
          >
            <div>
              <strong>@{activeAccount.handle}</strong>
              <span style={{ marginLeft: 8, fontSize: 13, color: "var(--text-2)" }}>
                {activeAccount.display_name} · 已登录 {activeAccount.server_url}
              </span>
            </div>
            <button
              type="button"
              className="outline-button"
              disabled={authBusy || !desktop}
              aria-label={`退出 @${activeAccount.handle} 登录`}
              onClick={() => void handleLogout(activeAccount.server_url)}
            >
              {authBusy ? "处理中…" : "退出登录"}
            </button>
          </div>
        ) : (
          <form
            onSubmit={event => {
              event.preventDefault();
              void handleSubmitAuth();
            }}
            style={{ display: "flex", flexDirection: "column", gap: 10 }}
          >
            <div style={{ display: "flex", gap: 8 }}>
              <button
                type="button"
                className={authMode === "login" ? "primary" : "outline-button"}
                onClick={() => setAuthMode("login")}
              >
                账号登录
              </button>
              <button
                type="button"
                className={authMode === "register" ? "primary" : "outline-button"}
                onClick={() => setAuthMode("register")}
              >
                注册新账号
              </button>
            </div>

            <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
              <input
                className="text-input"
                style={{ flex: 1, minWidth: 160 }}
                aria-label="账号标识 handle"
                value={handle}
                onChange={event => setHandle(event.target.value)}
                placeholder="账号标识 handle（如 alice，2–24 位小写字母/数字/-/_）"
              />
              {authMode === "register" && (
                <input
                  className="text-input"
                  style={{ flex: 1, minWidth: 150 }}
                  aria-label="显示名称"
                  value={displayName}
                  onChange={event => setDisplayName(event.target.value)}
                  placeholder="显示名称（选填）"
                />
              )}
              <input
                type="password"
                className="text-input"
                style={{ flex: 1, minWidth: 160 }}
                aria-label="登录密码"
                value={password}
                onChange={event => setPassword(event.target.value)}
                placeholder="密码（至少 6 位）"
              />
              <button
                type="submit"
                className="primary"
                disabled={authBusy || !desktop || !handle.trim() || !password}
              >
                {authBusy ? authButtons.busy : authButtons.idle}
              </button>
            </div>
          </form>
        )}
      </div>

      <div
        className="relay-room-form-card"
        style={{
          padding: 16,
          borderRadius: 10,
          border: "1px solid var(--line)",
          display: "flex",
          flexDirection: "column",
          gap: 12,
        }}
      >
        <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 8, flexWrap: "wrap" }}>
          <strong style={{ fontSize: 15 }}>2. 创建或加入共享协作房间</strong>
          <div style={{ display: "flex", gap: 8 }}>
            <button
              type="button"
              className={roomTab === "create" ? "primary" : "outline-button"}
              onClick={() => setRoomTab("create")}
            >
              创建新房间
            </button>
            <button
              type="button"
              className={roomTab === "join" ? "primary" : "outline-button"}
              onClick={() => setRoomTab("join")}
            >
              凭邀请码加入
            </button>
          </div>
        </div>

        <form
          onSubmit={event => {
            event.preventDefault();
            void handleSubmitRoom();
          }}
          style={{ display: "flex", flexDirection: "column", gap: 12 }}
        >
          {roomTab === "create" ? (
            <div style={{ display: "flex", gap: 8, flexWrap: "wrap" }}>
              <div style={{ flex: 2, minWidth: 200 }}>
                <label className="field-label" htmlFor="relay-room-name">房间名称</label>
                <input
                  id="relay-room-name"
                  className="text-input"
                  maxLength={80}
                  value={newRoomName}
                  onChange={event => setNewRoomName(event.target.value)}
                  placeholder="例如：架构演进协作组 / 周五头脑风暴"
                />
              </div>
              <div style={{ flex: 1, minWidth: 150 }}>
                <label className="field-label" htmlFor="relay-room-mode">协作模式</label>
                <select
                  id="relay-room-mode"
                  className="text-input"
                  value={newRoomMode}
                  onChange={event => setNewRoomMode(event.target.value as RelayRoomMode)}
                >
                  <option value="collaboration">{RELAY_ROOM_MODE_LABELS.collaboration}</option>
                  <option value="brainstorm">{RELAY_ROOM_MODE_LABELS.brainstorm}</option>
                </select>
              </div>
            </div>
          ) : (
            <div>
              <label className="field-label" htmlFor="relay-invite-code">房间邀请码</label>
              <input
                id="relay-invite-code"
                className="text-input"
                value={inviteCodeInput}
                onChange={event => setInviteCodeInput(event.target.value)}
                placeholder="输入对方分享的房间邀请码"
              />
            </div>
          )}

          <div>
            <label className="field-label" htmlFor="relay-target-group">绑定本地协作群</label>
            <select
              id="relay-target-group"
              className="text-input"
              value={targetLocalGroupId}
              onChange={event => setTargetLocalGroupId(event.target.value)}
            >
              <option value="">自动新建独立本地协作群（推荐）</option>
              {unboundGroups.map(group => (
                <option key={group.id} value={group.id}>
                  绑定已有群聊：{group.name}
                </option>
              ))}
            </select>
          </div>

          <div>
            <span className="field-label">勾选本房间要暴露的本机 Agent 与能力标签</span>
            <AgentExposureSelector
              eligibleAgents={eligibleAgents}
              selection={draftSelection}
              handleHint={activeAccount?.handle}
              disabled={roomBusy || !desktop}
              onChange={setDraftSelection}
            />
          </div>

          <div style={{ display: "flex", alignItems: "center", justifyContent: "space-between", gap: 10 }}>
            <span className="field-help" style={{ margin: 0 }}>
              {activeAccount
                ? `当前使用 @${activeAccount.handle} 身份在 ${activeAccount.server_url} 操作。`
                : "请先在上方登录当前 Relay Server 账号后再创建或加入房间。"}
            </span>
            <button
              type="submit"
              className="primary"
              disabled={
                roomBusy ||
                !desktop ||
                !activeAccount ||
                (roomTab === "create" ? !newRoomName.trim() : !inviteCodeInput.trim())
              }
            >
              {roomBusy ? roomButtons.busy : roomButtons.idle}
            </button>
          </div>
        </form>
      </div>

      <div style={{ display: "flex", flexDirection: "column", gap: 10 }}>
        <div className="field-caption settings-section-head">
          <span>3. 已绑定的本地协作群房间 ({boundRooms.length})</span>
        </div>
        {loading ? (
          <p className="field-help">正在读取已绑定的协作房间…</p>
        ) : boundRooms.length === 0 ? (
          <div
            style={{
              padding: "16px 12px",
              borderRadius: 8,
              border: "1px dashed var(--line)",
              textAlign: "center",
              fontSize: 13,
              color: "var(--muted)",
            }}
          >
            暂无已绑定的共享协作房间。登录 Relay 服务后可在上方创建新房间或凭邀请码加入。
          </div>
        ) : (
          boundRooms.map(room => {
            const roomAccount = accounts.find(acc => acc.server_url === room.server_url);
            return (
              <BoundRoomCard
                key={room.group_id}
                room={room}
                groupName={groupNameMap.get(room.group_id) ?? room.group_id}
                eligibleAgents={eligibleAgents}
                probes={probes}
                handleHint={roomAccount?.handle ?? activeAccount?.handle}
                onSaved={updated => {
                  setBoundRooms(prev =>
                    prev.map(item => (item.group_id === updated.group_id ? updated : item)),
                  );
                }}
                onError={onError}
              />
            );
          })
        )}
      </div>
    </div>
  );
}
