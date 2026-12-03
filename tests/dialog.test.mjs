import { after, test } from "node:test";
import assert from "node:assert/strict";
import { createServer } from "vite";

const server = await createServer({
  configFile: false,
  server: { middlewareMode: true, hmr: false, watch: { ignored: ["**/src-tauri/**"] } },
  optimizeDeps: { noDiscovery: true },
  appType: "custom",
});
after(() => server.close());

const { isBackdropPointerDown, shouldCloseOnBackdropClick } = await server.ssrLoadModule("/src/components/Dialog.tsx");

const rect = { left: 200, right: 600, top: 100, bottom: 500 };

test("does not close dialog when dragging selection from inside input to outside backdrop", () => {
  // Pointer down inside an <input> inside the dialog (not self target).
  const startedOnBackdrop = isBackdropPointerDown(false, rect, 260, 220);
  assert.equal(startedOnBackdrop, false);
  // Pointer released outside the dialog rect triggers click on <dialog> itself.
  assert.equal(shouldCloseOnBackdropClick(startedOnBackdrop, true, rect, 80, 220), false);
});

test("does not close dialog when pointer starts inside dialog padding and releases outside", () => {
  const startedOnBackdrop = isBackdropPointerDown(true, rect, 220, 120);
  assert.equal(startedOnBackdrop, false);
  assert.equal(shouldCloseOnBackdropClick(startedOnBackdrop, true, rect, 50, 120), false);
});

test("does not close dialog when pointer starts on backdrop and releases inside dialog", () => {
  const startedOnBackdrop = isBackdropPointerDown(true, rect, 50, 120);
  assert.equal(startedOnBackdrop, true);
  assert.equal(shouldCloseOnBackdropClick(startedOnBackdrop, true, rect, 300, 250), false);
  assert.equal(shouldCloseOnBackdropClick(startedOnBackdrop, false, rect, 300, 250), false);
});

test("closes dialog only when both pointerdown and click occur on backdrop outside dialog rect", () => {
  const startedOnBackdrop = isBackdropPointerDown(true, rect, 50, 120);
  assert.equal(startedOnBackdrop, true);
  assert.equal(shouldCloseOnBackdropClick(startedOnBackdrop, true, rect, 60, 125), true);
});
