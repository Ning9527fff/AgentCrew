import { agentName, providerKind, useAgents } from "../features/chats/api";
import Icon from "./Icon";
import codexIcon from "../assets/agents/codex.svg";
import deepseekIcon from "../assets/agents/deepseek.svg";
import geminiIcon from "../assets/agents/gemini.svg";
import claudeIcon from "../assets/agents/claude.svg";
export default function Avatar({ agent = "codex", small = false }: { agent?: string; small?: boolean }) {
  useAgents();
  const provider = providerKind(agent);
  const isApi = provider === "api" || agent.startsWith("api-");
  const icon = provider === "deepseek" ? deepseekIcon : provider === "gemini" ? geminiIcon : provider === "claude" ? claudeIcon : codexIcon;
  const apiInitial = (agentName(agent).trim().slice(0, 1) || "A").toUpperCase();
  return (
    <span className={`avatar avatar-${isApi ? "api" : provider} ${small ? "avatar-small" : ""}`} aria-hidden="true">
      {agent === "group" ? (
        <Icon name="group" size={small ? 19 : 23} />
      ) : agent === "me" ? (
        "我"
      ) : isApi ? (
        <span className="avatar-api-letter">{apiInitial}</span>
      ) : (
        <img className="agent-logo" src={icon} alt="" />
      )}
    </span>
  );
}
