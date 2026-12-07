import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export interface NotificationActivation { conversation_id: string | null }
export interface NotificationTarget {
  kind: "group" | "project" | "agent";
  owner_id: string;
  conversation_id: string;
}

// Listen before draining the backend's pending click. Serialize navigation so a
// slower session fetch cannot overwrite a more recent notification selection.
export function subscribeNotificationActivation(
  open: (activation: NotificationActivation) => Promise<void>,
  onError: (error: unknown) => void,
  transport = {
    listen: (callback: () => void) => listen("agentcrew:notification-open", callback),
    take: () => invoke<NotificationActivation | null>("notification_take_activation"),
  },
): () => void {
  let disposed = false;
  let unlisten: UnlistenFn | undefined;
  let pending = Promise.resolve();
  const drain = () => {
    pending = pending.then(async () => {
      if (disposed) return;
      const activation = await transport.take();
      // A taken activation must be handled even if React cleaned up the listener
      // while IPC was in flight. Otherwise that click would be lost.
      if (activation) await open(activation);
    }).catch(onError);
  };
  void transport.listen(drain).then(stop => {
    if (disposed) { stop(); return; }
    unlisten = stop;
    drain();
  }).catch(onError);
  return () => { disposed = true; unlisten?.(); };
}
