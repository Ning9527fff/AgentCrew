// Read public model metadata from the installed Harness, without reading credentials.
// argv: <resources dir> <providers output file> <dsh home>
// The DeepSeek route comes from the installed Harness catalog. Extra routes come from the static
// `llm-pi-ai` section of the desktop profile's cordis.patch.yml (only hand-declared `models` lists;
// `apiKeyEnv` stays a reference name, secrets are never read).
const { pathToFileURL } = require('node:url');
const { join } = require('node:path');
const fs = require('node:fs');

function desktopProviders(root, home) {
  try {
    const file = join(home, 'profiles', 'desktop', 'cordis.patch.yml');
    if (!fs.existsSync(file)) return {};
    const yaml = require(join(root, 'app.asar/dsh/node_modules/yaml/dist/index.js'));
    const entries = yaml.parse(fs.readFileSync(file, 'utf8'));
    if (!Array.isArray(entries)) return {};
    const entry = entries.find(e => e && (e.id === 'llm-pi-ai' || /dsh-llm-pi-ai$/.test(String(e.name || ''))));
    const providers = entry && entry.config && entry.config.providers;
    return providers && typeof providers === 'object' && !Array.isArray(providers) ? providers : {};
  } catch { return {}; }
}

(async () => {
  const root = process.argv[2];
  const providersFile = process.argv[3];
  const home = process.argv[4];
  const runtime = await import(pathToFileURL(join(root, 'app.asar/dsh/node_modules/@deepseek-ai/dsh-llm-deepseek/lib/index.js')));
  const options = runtime.resolveAdapterOptions({});
  const models = options.models;
  const adapter = new runtime.DeepSeekAdapter({ options: () => options });
  const result = await Promise.all(models.map(async (model, index) => {
    const info = await adapter.resolveModel("deepseek-official", model.id);
    return { model: model.id, provider: 'deepseek-official', displayName: model.name || model.id, isDefault: index === 0,
      supportedReasoningEfforts: info.reasoning.efforts.map(e => ({ reasoningEffort: e.id, description: e.description })),
      defaultReasoningEffort: info.reasoning.defaultEffort };
  }));

  const used = {};
  for (const [route, profile] of Object.entries(desktopProviders(root, home))) {
    if (route === 'deepseek-official' || !profile || !Array.isArray(profile.models) || !profile.models.length) continue;
    const label = profile.displayName || route;
    for (const m of profile.models) {
      if (!m || typeof m.id !== 'string' || !m.id) continue;
      const efforts = m.reasoningEfforts && typeof m.reasoningEfforts === 'object' ? Object.keys(m.reasoningEfforts) : [];
      const preferred = typeof profile.reasoning === 'string' && efforts.includes(profile.reasoning) ? profile.reasoning : efforts.find(e => e !== 'off') || efforts[0];
      result.push({ model: `${route}:${m.id}`, provider: route, wireModel: m.id,
        displayName: `${m.name || m.id} · ${label}`, isDefault: false,
        supportedReasoningEfforts: efforts.map(e => ({ reasoningEffort: e, description: e })),
        ...(efforts.length ? { defaultReasoningEffort: preferred } : {}) });
    }
    used[route] = profile;
  }
  if (providersFile) fs.writeFileSync(providersFile, JSON.stringify(used));
  console.log(JSON.stringify(result));
})().catch(() => { console.error('Harness model catalog unavailable'); process.exitCode = 1; });
