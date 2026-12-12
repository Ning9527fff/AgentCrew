import { agentName, providerKind, useAgents } from "../features/chats/api";
import Icon from "./Icon";
import codexIcon from "../assets/agents/codex.svg";
import deepseekIcon from "../assets/agents/deepseek.svg";
import geminiIcon from "../assets/agents/gemini.svg";
import claudeIcon from "../assets/agents/claude.svg";
import antigravityIcon from "../assets/agents/antigravity.svg";
import traeIcon from "../assets/agents/trae.svg";

const PROVIDER_ICONS: Record<string, string> = {
  codex: codexIcon,
  deepseek: deepseekIcon,
  gemini: geminiIcon,
  claude: claudeIcon,
  antigravity: antigravityIcon,
  trae: traeIcon,
};

const GROUP_TONES = ["indigo", "teal", "amber", "rose", "violet", "sky"] as const;

function groupToneFor(name: string): (typeof GROUP_TONES)[number] {
  let hash = 0;
  for (let i = 0; i < name.length; i += 1) {
    hash = (hash * 31 + name.charCodeAt(i)) >>> 0;
  }
  return GROUP_TONES[hash % GROUP_TONES.length];
}

function groupInitialFor(name: string): string {
  const trimmed = name.trim();
  if (!trimmed) return "群";
  // Prefer the first meaningful CJK or Latin character (skip leading date digits/punctuation if followed by text)
  const meaningful = trimmed.match(/[\p{Script=Han}A-Za-z]/u);
  return (meaningful ? meaningful[0] : [...trimmed][0] ?? "群").toUpperCase();
}

export default function Avatar({
  agent = "codex",
  small = false,
  label,
}: {
  agent?: string;
  small?: boolean;
  label?: string;
}) {
  useAgents();
  const provider = providerKind(agent);
  const isApi = provider === "api" || agent.startsWith("api-");
  const icon = PROVIDER_ICONS[provider] ?? codexIcon;
  const apiInitial = (agentName(agent).trim().slice(0, 1) || "A").toUpperCase();
  const isNamedGroup = agent === "group" && !!label?.trim();
  const groupTone = isNamedGroup ? ` avatar-group-${groupToneFor(label!)}` : "";
  return (
    <span className={`avatar avatar-${isApi ? "api" : provider}${groupTone} ${small ? "avatar-small" : ""}`} aria-hidden="true">
      {agent === "group" ? (
        isNamedGroup ? (
          <span className="avatar-group-letter">{groupInitialFor(label!)}</span>
        ) : (
          <Icon name="group" size={small ? 19 : 23} />
        )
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
