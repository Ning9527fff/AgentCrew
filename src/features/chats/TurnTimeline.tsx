import { memo, useCallback, useEffect, useRef, useState, type RefObject } from "react";
import type { TimelineTurn } from "./turn-timeline";

interface TurnTimelineProps {
  turns: TimelineTurn[];
  isGroup: boolean;
  feedRef: RefObject<HTMLDivElement | null>;
  shellRef: RefObject<HTMLDivElement | null>;
  onSelectTurn: (turnId: string) => void;
}

export default memo(function TurnTimeline({
  turns,
  isGroup,
  feedRef,
  shellRef,
  onSelectTurn,
}: TurnTimelineProps) {
  const [activeId, setActiveId] = useState<string>(() => turns.at(-1)?.id ?? "");
  const [hovered, setHovered] = useState<{ turn: TimelineTurn; top: number } | null>(null);
  const rafRef = useRef<number | null>(null);

  const computeActiveTurn = useCallback(() => {
    const feedEl = feedRef.current;
    if (!feedEl || turns.length === 0) return;

    const distanceFromBottom = feedEl.scrollHeight - feedEl.scrollTop - feedEl.clientHeight;
    if (distanceFromBottom <= 24) {
      setActiveId(turns[turns.length - 1].id);
      return;
    }

    const feedRect = feedEl.getBoundingClientRect();
    const anchorY = feedRect.top + Math.min(140, feedRect.height * 0.3);
    let matched = turns[0].id;

    for (const turn of turns) {
      const node = feedEl.querySelector<HTMLElement>(`[data-turn-id="${CSS.escape(turn.id)}"]`);
      if (!node) continue;
      const top = node.getBoundingClientRect().top;
      if (top <= anchorY) {
        matched = turn.id;
      } else {
        break;
      }
    }
    setActiveId(matched);
  }, [feedRef, turns]);

  useEffect(() => {
    const feedEl = feedRef.current;
    if (!feedEl || turns.length < 2) return;

    computeActiveTurn();
    const onScroll = () => {
      if (rafRef.current !== null) return;
      rafRef.current = window.requestAnimationFrame(() => {
        rafRef.current = null;
        computeActiveTurn();
      });
    };

    feedEl.addEventListener("scroll", onScroll, { passive: true });
    window.addEventListener("resize", onScroll, { passive: true });
    return () => {
      feedEl.removeEventListener("scroll", onScroll);
      window.removeEventListener("resize", onScroll);
      if (rafRef.current !== null) {
        window.cancelAnimationFrame(rafRef.current);
        rafRef.current = null;
      }
    };
  }, [computeActiveTurn, feedRef, turns.length]);

  useEffect(() => {
    if (!hovered) return;
    const latest = turns.find(item => item.id === hovered.turn.id);
    if (!latest) {
      setHovered(null);
    } else if (latest !== hovered.turn) {
      setHovered(prev => (prev ? { ...prev, turn: latest } : null));
    }
  }, [turns, hovered]);

  const handleEnterDot = useCallback(
    (turn: TimelineTurn, target: HTMLButtonElement) => {
      const shellEl = shellRef.current;
      if (!shellEl) {
        setHovered({ turn, top: 80 });
        return;
      }
      const shellRect = shellEl.getBoundingClientRect();
      const dotRect = target.getBoundingClientRect();
      const centerY = dotRect.top - shellRect.top + dotRect.height / 2;
      const cardHalfHeight = 76;
      const minTop = cardHalfHeight + 10;
      const maxTop = Math.max(minTop, shellRect.height - cardHalfHeight - 10);
      const clampedTop = Math.min(Math.max(centerY, minTop), maxTop);
      setHovered({ turn, top: clampedTop });
    },
    [shellRef],
  );

  if (turns.length < 2) return null;

  const activeIndex = turns.findIndex(turn => turn.id === activeId);

  return (
    <nav
      className="turn-timeline"
      aria-label="对话轮次导航"
      onMouseLeave={() => setHovered(null)}
    >
      <div className="turn-timeline-rail">
        {turns.map((turn, idx) => {
          const isActive = turn.id === activeId;
          const isHovered = hovered?.turn.id === turn.id;
          const isPast = activeIndex >= 0 && idx < activeIndex;
          const dotClasses = [
            "turn-timeline-dot",
            isActive ? "is-active" : "",
            isHovered ? "is-hovered" : "",
            isPast ? "is-past" : "",
            turn.active ? "is-streaming" : "",
          ]
            .filter(Boolean)
            .join(" ");

          return (
            <button
              key={turn.id}
              type="button"
              className={dotClasses}
              aria-label={`跳转到第 ${turn.index} 轮：${turn.prompt}`}
              aria-current={isActive ? "location" : undefined}
              onMouseEnter={event => handleEnterDot(turn, event.currentTarget)}
              onFocus={event => handleEnterDot(turn, event.currentTarget)}
              onBlur={() => setHovered(null)}
              onClick={() => {
                setActiveId(turn.id);
                onSelectTurn(turn.id);
              }}
            >
              <span className="turn-timeline-dot-core" aria-hidden="true" />
            </button>
          );
        })}
      </div>

      {hovered && (
        <div
          className="turn-timeline-card"
          style={{ top: `${hovered.top}px` }}
          role="tooltip"
        >
          <div className="turn-timeline-title">{hovered.turn.prompt}</div>
          {hovered.turn.preview && (
            <div className="turn-timeline-preview">{hovered.turn.preview}</div>
          )}
          <div className="turn-timeline-footer">
            <span className="turn-timeline-meta">
              <span>{hovered.turn.index} of {hovered.turn.total}</span>
              {isGroup && hovered.turn.replyCount > 0 && (
                <span className="turn-timeline-group-badge">
                  {hovered.turn.replyAgents.length > 0
                    ? `${hovered.turn.replyAgents.slice(0, 2).join("、")}${hovered.turn.replyCount > 1 ? ` · ${hovered.turn.replyCount} 条回复` : ""}`
                    : `${hovered.turn.replyCount} 条回复`}
                </span>
              )}
            </span>
            {hovered.turn.timestamp && (
              <time className="turn-timeline-time">{hovered.turn.timestamp}</time>
            )}
          </div>
        </div>
      )}
    </nav>
  );
});
