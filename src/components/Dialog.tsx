import { useEffect, useRef, type ReactNode } from "react";
import Icon from "./Icon";

type DialogRect = Pick<DOMRect, "left" | "right" | "top" | "bottom">;

export function isOutsideDialogRect(rect: DialogRect, clientX: number, clientY: number): boolean {
  return clientX < rect.left || clientX > rect.right || clientY < rect.top || clientY > rect.bottom;
}

export function isBackdropPointerDown(
  isSelfTarget: boolean,
  rect: DialogRect,
  clientX: number,
  clientY: number,
): boolean {
  return isSelfTarget && isOutsideDialogRect(rect, clientX, clientY);
}

export function shouldCloseOnBackdropClick(
  startedOnBackdrop: boolean,
  isSelfTarget: boolean,
  rect: DialogRect,
  clientX: number,
  clientY: number,
): boolean {
  return startedOnBackdrop && isSelfTarget && isOutsideDialogRect(rect, clientX, clientY);
}

export default function Dialog({ title, children, onClose, wide = false, className = "" }: { title: string; children: ReactNode; onClose: () => void; wide?: boolean; className?: string }) {
  const ref = useRef<HTMLDialogElement>(null);
  const returnFocus = useRef(document.activeElement instanceof HTMLElement ? document.activeElement : null);
  const pointerDownOnBackdrop = useRef(false);
  const close = useRef(onClose); close.current = onClose;
  useEffect(() => {
    const element = ref.current;
    element?.showModal();
    const target = element?.querySelector<HTMLElement>("[autofocus], input:not([type=hidden]), textarea, select") ?? element;
    target?.focus();
    return () => { element?.close(); returnFocus.current?.focus(); };
  }, []);
  return <dialog ref={ref} tabIndex={-1} className={`dialog ${wide ? "dialog-wide" : ""} ${className}`.trim()} aria-label={title} onCancel={event => { event.preventDefault(); close.current(); }} onPointerDown={event => {
    pointerDownOnBackdrop.current = isBackdropPointerDown(
      event.target === event.currentTarget,
      event.currentTarget.getBoundingClientRect(),
      event.clientX,
      event.clientY,
    );
  }} onClick={event => {
    const startedOnBackdrop = pointerDownOnBackdrop.current;
    pointerDownOnBackdrop.current = false;
    if (shouldCloseOnBackdropClick(
      startedOnBackdrop,
      event.target === event.currentTarget,
      event.currentTarget.getBoundingClientRect(),
      event.clientX,
      event.clientY,
    )) {
      close.current();
    }
  }}><div className="dialog-heading"><div><h2>{title}</h2></div><button className="icon-button" onClick={onClose} aria-label="关闭弹窗"><Icon name="close" /></button></div>{children}</dialog>;
}
