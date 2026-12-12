import { after, test } from "node:test";
import assert from "node:assert/strict";
import React from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { createServer } from "vite";

const server = await createServer({
  configFile: false,
  server: { middlewareMode: true, hmr: false, watch: { ignored: ["**/src-tauri/**"] } },
  optimizeDeps: { noDiscovery: true },
  appType: "custom",
});
after(() => server.close());

const { default: UsageDashboard, PROVIDER_SERIES } = await server.ssrLoadModule(
  "/src/features/usage/UsageDashboard.tsx",
);

test("uses six distinct provider CSS color tokens and distinct marker shapes", () => {
  const colors = new Set(PROVIDER_SERIES.map((s) => s.colorVar));
  const markers = new Set(PROVIDER_SERIES.map((s) => s.marker));
  assert.equal(colors.size, 6);
  assert.equal(markers.size, 6);
});

test("renders saved cache badge, 6-provider legend stats, and suppresses idle zero markers", () => {
  const html = renderToStaticMarkup(
    React.createElement(UsageDashboard, {
      days: 7,
      loading: false,
      embedded: true,
      onChangeDays: () => {},
      onRefresh: () => {},
      data: {
        updatedAt: 1795768000,
        rangeDays: 7,
        granularity: "day",
        codexLimits: { available: false, windows: [], resetCreditsCount: 0 },
        summary: {
          totalCostUsd: 11.3,
          savedCostUsd: 2.4,
          totalInputTokens: 1_920_000,
          totalOutputTokens: 165_000,
          totalCachedTokens: 1_360_000,
          cacheHitRate: 70.8,
          totalTurns: 23,
          groupTurns: 15,
          privateTurns: 8,
          completedTurns: 23,
          failedTurns: 0,
          activeDays: 3,
        },
        daily: [
          {
            date: "11-26",
            codexCost: 3.2,
            deepseekCost: 0,
            geminiCost: 5.2,
            claudeCost: 0,
            antigravityCost: 1.4,
            traeCost: 0,
            codexTurns: 4,
            deepseekTurns: 0,
            geminiTurns: 6,
            claudeTurns: 0,
            antigravityTurns: 3,
            traeTurns: 0,
            codexTokens: 400_000,
            deepseekTokens: 0,
            geminiTokens: 800_000,
            claudeTokens: 0,
            antigravityTokens: 280_000,
            traeTokens: 0,
          },
          {
            date: "11-27",
            codexCost: 0.82,
            deepseekCost: 0.03,
            geminiCost: 0,
            claudeCost: 0,
            antigravityCost: 0,
            traeCost: 0.65,
            codexTurns: 3,
            deepseekTurns: 5,
            geminiTurns: 0,
            claudeTurns: 0,
            antigravityTurns: 0,
            traeTurns: 2,
            codexTokens: 180_000,
            deepseekTokens: 240_000,
            geminiTokens: 0,
            claudeTokens: 0,
            antigravityTokens: 0,
            traeTokens: 185_000,
          },
        ],
        models: [
          {
            providerKind: "gemini",
            agentId: "gemini",
            model: "gemini-3-pro",
            turns: 6,
            inputTokens: 750_000,
            outputTokens: 50_000,
            cachedTokens: 600_000,
            cacheHitRate: 80,
            costUsd: 5.2,
          },
          {
            providerKind: "antigravity",
            agentId: "antigravity",
            model: "gemini-2.5-pro",
            turns: 3,
            inputTokens: 250_000,
            outputTokens: 30_000,
            cachedTokens: 180_000,
            cacheHitRate: 72,
            costUsd: 1.4,
          },
          {
            providerKind: "trae",
            agentId: "trae",
            model: "claude-sonnet-4-20250514",
            turns: 2,
            inputTokens: 170_000,
            outputTokens: 15_000,
            cachedTokens: 80_000,
            cacheHitRate: 47.1,
            costUsd: 0.65,
          },
          {
            providerKind: "deepseek",
            agentId: "deepseek",
            model: "deepseek-chat",
            turns: 5,
            inputTokens: 210_000,
            outputTokens: 30_000,
            cachedTokens: 150_000,
            cacheHitRate: 71.4,
            costUsd: 0.03,
          },
        ],
        agents: [],
      },
    }),
  );

  assert.match(html, /约省 \$2\.40/);
  assert.match(html, /\$0\.030 \/ 5轮/);
  assert.match(html, /Antigravity/);
  assert.match(html, /\$1\.40 \/ 3轮/);
  assert.match(html, /Trae/);
  assert.match(html, /\$0\.65 \/ 2轮/);
  assert.match(html, /微额放大/);
  assert.doesNotMatch(html, /·/);
});
