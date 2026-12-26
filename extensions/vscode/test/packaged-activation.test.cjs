const assert = require("node:assert/strict");
const { execFileSync } = require("node:child_process");
const fs = require("node:fs");
const { createRequire } = require("node:module");
const os = require("node:os");
const path = require("node:path");
const { test } = require("node:test");
const { name, version } = require("../package.json");

test("the packaged VSIX loads its own client and activates in an empty workspace", async (t) => {
  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "nexum-vsix-")));
  t.after(() => fs.rmSync(tmp, { recursive: true, force: true }));
  const vsix = path.resolve(__dirname, "..", name + "-" + version + ".vsix");
  if (process.platform === "win32") {
    execFileSync("tar.exe", ["-xf", vsix, "-C", tmp]);
  } else {
    execFileSync("unzip", ["-q", vsix, "-d", tmp]);
  }

  // Supply only the host API, outside the extracted extension. Loading the
  // build tree directly would let missing dependencies resolve from npm ci.
  const host = path.join(tmp, "node_modules", "vscode.js");
  fs.mkdirSync(path.dirname(host));
  fs.copyFileSync(path.join(__dirname, "vscode-stub.cjs"), host);
  const root = path.join(tmp, "extension");
  const load = createRequire(path.join(root, "package.json"));
  const manifest = load("./package.json");
  assert.equal(manifest.name, name);
  assert.equal(manifest.version, version);
  const { commands, messages, lines, channel } = require(host).observed;
  const before = new Set(Object.keys(require.cache));
  const extension = load(manifest.main);
  assert.ok(require.cache[load.resolve("vscode-languageclient/node")], "language client loaded");

  const context = { subscriptions: [] };
  await extension.activate(context);
  try {
    const declared = manifest.contributes.commands.map(({ command }) => command);
    assert.deepEqual([...commands.keys()].sort(), declared.sort());
    await commands.get("nexumGraph.showSemanticDiff")();
    assert.match(messages[0], /active editor/);
    await commands.get("nexumGraph.restartLanguageClients")();
    assert.match(lines[0], /clients cleared/);
    await commands.get("nexumGraph.showOutput")();
    assert.deepEqual(channel.shown, { preserveFocus: true });
  } finally {
    await extension.deactivate();
    for (const item of context.subscriptions.reverse()) item.dispose();
  }
  assert.equal(commands.size, 0);
  assert.equal(channel.disposed, true);
  for (const file of Object.keys(require.cache)) {
    if (!before.has(file)) assert.ok(file.startsWith(root + path.sep), "External module: " + file);
  }
});
