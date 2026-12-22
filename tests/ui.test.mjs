// Drives the built frontend (mock backend) in Chromium.
// Usage: npm run build && npm run test:ui
// First time on a machine: npx playwright install chromium
// (or set CHROMIUM_PATH to a Chromium you already have)
import { createRequire } from "node:module";
import { execSync, spawn } from "node:child_process";
import assert from "node:assert/strict";

const require = createRequire(import.meta.url);
let playwright;
try {
  playwright = require("playwright");
} catch {
  const root = execSync("npm root -g").toString().trim();
  playwright = require(`${root}/playwright`);
}

const PORT = 4174;
const server = spawn(process.execPath, ["node_modules/vite/bin/vite.js", "preview", "--port", String(PORT), "--strictPort"], { stdio: "pipe" });
// Also clean up when browser startup throws before the test runner reaches its end.
process.once("exit", () => server.kill());
await new Promise((resolve, reject) => {
  server.stdout.on("data", (d) => d.toString().includes("localhost") && resolve());
  server.on("exit", (c) => reject(new Error(`preview exited ${c}`)));
  setTimeout(() => reject(new Error("preview timeout")), 20000);
});

const browser = await playwright.chromium.launch({ executablePath: process.env.CHROMIUM_PATH || undefined });
const page = await browser.newPage({ viewport: { width: 1200, height: 800 } });
// The tests before the full-view ones exercise the compact grid and its value tray.
await page.addInitScript(() => {
  if (localStorage.getItem("quackpad.gridView") === null) localStorage.setItem("quackpad.gridView", "compact");
});
const errors = [];
page.on("pageerror", (e) => errors.push(e));
let failures = 0;

async function test(name, fn) {
  try {
    await fn();
    console.log(`ok   ${name}`);
  } catch (e) {
    failures++;
    console.log(`FAIL ${name}\n     ${e.message.split("\n").join("\n     ")}`);
    await page.screenshot({ path: `tests/fail-${name.replace(/\W+/g, "_")}.png` });
  }
}

// Monaco maps KeyMod.CtrlCmd to Cmd on macOS and Ctrl elsewhere, so the test
// has to press what this platform's Monaco listens for.
const MAC = process.platform === "darwin";
const MOD = MAC ? "Meta" : "Control";
// "go to start of file" is Cmd+Up on macOS, Ctrl+Home elsewhere.
const TOP = MAC ? "Meta+ArrowUp" : "Control+Home";
const BOTTOM = MAC ? "Meta+ArrowDown" : "Control+End";
const SELECT_BOTTOM = MAC ? "Meta+Shift+ArrowDown" : "Control+Shift+End";
// Trigger-suggest is Ctrl+Space everywhere: CtrlCmd+Space off macOS,
// WinCtrl+Space on macOS.
const SUGGEST = "Control+Space";
const lastRun = () => page.evaluate(() => window.__mock.runs.at(-1));
async function setText(text) {
  await page.click(".monaco-editor .view-lines");
  await page.keyboard.press(`${MOD}+A`);
  await page.keyboard.press("Delete");
  await page.keyboard.insertText(text);
}
async function runKey() {
  await page.keyboard.press(`${MOD}+Enter`);
  await page.waitForFunction(() => !document.body.classList.contains("running"));
  await page.waitForTimeout(50);
}
async function canvasRunKey(id) {
  const before = await page.evaluate((canvasId) => window.__mock.canvasRuns[canvasId].length, id);
  await page.keyboard.press(`${MOD}+Enter`);
  await page.waitForFunction(({ canvasId, before }) => {
    const runs = window.__mock.canvasRuns[canvasId];
    return runs.length > before && !["pending", "running"].includes(runs.at(-1).state);
  }, { canvasId: id, before });
}
const editorText = () => page.$eval(".monaco-editor .view-lines", (e) => e.textContent.replace(/\u00a0/g, " "));
async function suggestions() {
  await page.waitForSelector(".suggest-widget.visible .monaco-list-row", { timeout: 3000 });
  return page.$$eval(".suggest-widget.visible .monaco-list-row", (rows) => rows.map((r) => r.getAttribute("aria-label") ?? r.textContent));
}

async function draftAgentRequest() {
  await page.keyboard.press(`${MOD}+Shift+P`);
  await page.keyboard.insertText("Draft agent request from selection");
  await page.keyboard.press("Enter");
}

await page.goto(`http://localhost:${PORT}/`);
await page.waitForSelector(".monaco-editor .view-lines");
await page.waitForFunction(() => document.getElementById("status-left").textContent.includes("Connected"));

await test("loads saved page", async () => {
  const text = await page.$eval(".monaco-editor .view-lines", (e) => e.textContent);
  assert.match(text.replace(/ /g, " "), /select 42 as answer/);
});

await test("Ctrl and Cmd font shortcuts shrink, grow and reset without editing SQL", async () => {
  await page.click(".monaco-editor .view-lines");
  const original = await editorText();
  const size = () => page.$eval(".monaco-editor .view-lines", el => parseFloat(getComputedStyle(el).fontSize));
  const initial = await size();
  await page.keyboard.press("Control+-");
  assert.equal(await size(), initial - 1);
  await page.keyboard.press(`${MOD}+=`);
  assert.equal(await size(), initial);
  await page.keyboard.press("Control+-");
  await page.keyboard.press("Control+0");
  assert.equal(await size(), 13);
  assert.equal(await editorText(), original);
});

await test("Cmd+Enter with no selection runs the whole page", async () => {
  await setText("select 1;\nselect 2;\nselect 3");
  await page.keyboard.press(TOP);
  await runKey();
  assert.equal(await lastRun(), "select 1;\nselect 2;\nselect 3");
  const cells = await page.$$eval(".grid-cell:not(.grid-gutter)", (c) => c.map((x) => x.textContent));
  assert.ok(cells.some((c) => c.includes("select 1;")), cells.join("|"));
  assert.match(await page.textContent("#status-left"), /3 statements/);
});

await test("Cmd+Enter with a selection runs only the selection", async () => {
  await page.keyboard.press(TOP);
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Home");
  await page.keyboard.press("Shift+End");
  await runKey();
  assert.equal(await lastRun(), "select 2;");
});

await test("error marks the failing statement and shows the message", async () => {
  await setText("select 1;\nselect boom;\nselect 3");
  await page.keyboard.press(TOP);
  await runKey();
  const msg = await page.textContent(".grid-message");
  assert.match(msg, /Statement 2 of 3 \(line 2\): Catalog Error: boom/);
  await page.waitForSelector(".squiggly-error", { timeout: 2000 });
  assert.match(await page.textContent("#status-left"), /Error/);
});

await test("function completion inserts call and shows parameter hints", async () => {
  await setText("select regexp_rep");
  const items = await suggestions();
  assert.ok(items.some((i) => i.includes("regexp_replace")), items.join("|"));
  await page.keyboard.press("Enter");
  await page.waitForSelector(".parameter-hints-widget.visible", { timeout: 3000 });
  const hint = await page.textContent(".parameter-hints-widget.visible");
  assert.match(hint, /string VARCHAR/);
  assert.match(hint, /regexp_replace/);
  const line = await page.$eval(".monaco-editor .view-lines", (e) => e.textContent.replace(/ /g, " "));
  assert.match(line, /select regexp_replace\(\)/);
  await page.keyboard.type("'a', ");
  await page.waitForTimeout(300);
  const active = await page.$eval(".parameter-hints-widget.visible .parameter.active", (e) => e.textContent);
  assert.equal(active, "regex VARCHAR");
});

await test("alias.column completion", async () => {
  await page.keyboard.press("Escape");
  await setText("select e. from events e");
  await page.keyboard.press(TOP);
  for (let i = 0; i < "select e.".length; i++) await page.keyboard.press("ArrowRight");
  await page.keyboard.press(SUGGEST);
  const items = await suggestions();
  assert.ok(items.some((i) => i.includes("event_type")), items.join("|"));
  assert.ok(!items.some((i) => i.includes("regexp_replace")), "functions should not appear after alias.");
});

await test("tables prioritised after FROM, qualified outside current schema", async () => {
  await page.keyboard.press("Escape");
  await setText("select * from ord");
  const items = await suggestions();
  assert.ok(items.some((i) => i.includes("remote.sales.orders")), items.join("|"));
});

await test("extension index functions are offered", async () => {
  await page.keyboard.press("Escape");
  await setText("select h3_latlng");
  const items = await suggestions();
  assert.ok(items.some((i) => i.includes("h3_latlng_to_cell")), items.join("|"));
});

await test("large results are virtualised", async () => {
  await page.keyboard.press("Escape");
  await setText("select many");
  await runKey();
  const n = await page.$$eval(".grid-gutter", (c) => c.length);
  assert.ok(n > 5 && n < 200, `rendered ${n} rows`);
  assert.match(await page.textContent("#status-left"), /5,000 rows/);
  await page.$eval(".grid-scroller", (s) => (s.scrollTop = 24 * 4000));
  await page.waitForTimeout(100);
  const first = await page.$eval(".grid-gutter", (g) => Number(g.textContent));
  assert.ok(first > 3900, `first rendered row ${first}`);
});

await test("grid selection copies TSV", async () => {
  await page.$eval(".grid-scroller", (s) => (s.scrollTop = 0));
  await page.waitForTimeout(100);
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.click('.grid-cell[data-r="1"][data-c="1"]');
  await page.click('.grid-cell[data-r="2"][data-c="1"]', { modifiers: ["Shift"] });
  await page.keyboard.press(`${MOD}+C`);
  const clip = await page.evaluate(() => navigator.clipboard.readText());
  assert.equal(clip, "n\n1\n2");
});

await test("nested result cells open readable JSON and copy the full value", async () => {
  await setText("select nested_result");
  await runKey();
  const cell = page.locator('.grid-body .grid-cell[data-r="0"][data-c="0"]');
  await cell.waitFor();
  assert.match(await cell.textContent(), /1 items/);
  assert.equal(await page.locator(".grid-inline-detail").count(), 1);
  const cellBox = await cell.boundingBox();
  const detailBox = await page.locator(".grid-inline-detail").boundingBox();
  const gridBox = await page.locator(".grid-scroller").boundingBox();
  assert.ok(detailBox.height <= gridBox.height / 2, "expanded values must leave room for result rows");
  assert.equal(Math.round(detailBox.y), Math.round(cellBox.y + cellBox.height));
  const shown = await page.locator(".grid-viewer-body").textContent();
  assert.equal(JSON.parse(shown)[0].sections[0].id, "about");
  assert.equal(JSON.parse(shown)[0].name, null);
  await page.context().grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.click(".grid-viewer-copy");
  assert.equal(JSON.parse(await page.evaluate(() => navigator.clipboard.readText()))[0].id, "basic_info");
  await page.keyboard.press("Escape");
  assert.equal(await page.locator(".grid-inline-detail").count(), 0);
});

await test("clicking a result column sorts visible rows in both directions", async () => {
  await setText("select many");
  await runKey();
  const head = page.locator('.grid-head[data-c="1"]');
  await head.click();
  assert.equal(await head.getAttribute("aria-sort"), "ascending");
  assert.equal(await page.locator('.grid-body .grid-cell[data-r="0"][data-c="1"]').textContent(), "1");
  await head.click();
  assert.equal(await head.getAttribute("aria-sort"), "descending");
  assert.equal(await page.locator('.grid-body .grid-cell[data-r="0"][data-c="1"]').textContent(), "4999");
});

await test("page autosaves", async () => {
  await setText("select 'autosaved'");
  await page.waitForTimeout(700);
  assert.equal(await page.evaluate(() => window.__mock.files.page), "select 'autosaved'");
});

await test("Cmd+. cancels a running query", async () => {
  await page.evaluate(() => (window.__mock.delayMs = 800));
  await page.click(".monaco-editor .view-lines");
  await page.keyboard.press(`${MOD}+Enter`);
  await page.waitForTimeout(100);
  assert.match(await page.textContent("#status-left"), /Running/);
  await page.keyboard.press(`${MOD}+Period`);
  await page.waitForTimeout(50);
  assert.equal(await page.evaluate(() => window.__mock.cancels), 1);
  await page.waitForFunction(() => !document.body.classList.contains("running"));
  await page.evaluate(() => (window.__mock.delayMs = 0));
});

await test("startup SQL editor toggles with Cmd+, and Esc", async () => {
  await page.click(".monaco-editor .view-lines");
  await page.keyboard.press(`${MOD}+Comma`);
  await page.waitForSelector("#banner:not([hidden])");
  await page.waitForFunction(() => /startup/.test(document.querySelector(".monaco-editor .view-lines")?.textContent ?? ""));
  await page.keyboard.press("Escape");
  await page.waitForSelector("#banner", { state: "hidden" });
});

await test("run target shows and switches", async () => {
  assert.equal(await page.textContent("#status-target"), "on remote (Quack)");
  await page.click("#status-target");
  await page.waitForFunction(() => document.getElementById("status-target").textContent === "local");
  assert.equal(await page.evaluate(() => window.__mock.target), "local");
  await page.click(".monaco-editor .view-lines");
  await page.keyboard.press(`${MOD}+Shift+T`);
  await page.waitForFunction(() => document.getElementById("status-target").textContent === "on remote (Quack)");
});

await test("lint marks problems as you type", async () => {
  await setText("selec 1;\nselect nope_col from events");
  await page.waitForSelector(".squiggly-error", { timeout: 4000 });
  await page.waitForSelector(".squiggly-warning", { timeout: 4000 });
  const lints = await page.evaluate(() => window.__mock.lints);
  await page.keyboard.type(" ");
  await page.waitForTimeout(150);
  assert.equal(await page.evaluate(() => window.__mock.lints), lints, "lint is debounced");
  await page.keyboard.press(`${MOD}+A`);
  await page.keyboard.insertText("select 1");
  await page.waitForFunction(() => !document.querySelector(".squiggly-error, .squiggly-warning"), null, { timeout: 4000 });
});

await test("Cmd+Shift+F formats the page", async () => {
  await setText("select a,b from events where a=1");
  await page.keyboard.press(`${MOD}+Shift+F`);
  await page.waitForFunction(() => document.querySelectorAll(".monaco-editor .view-line").length >= 5, null, { timeout: 3000 });
  const text = await page.$eval(".monaco-editor .view-lines", (e) => e.innerText.replace(/\u00a0/g, " "));
  assert.match(text, /select\s+a,\s+b\s+from\s+events\s+where\s+a = 1/);
});

await test("schema sidebar toggles and inserts on double-click", async () => {
  await page.keyboard.press(`${MOD}+B`);
  await page.waitForSelector("#sidebar:not([hidden])");
  await page.fill("#schema-filter", "event");
  await page.waitForSelector(".tree-row.column");
  await page.dblclick('.tree-row.column:has-text("event_type")');
  await page.waitForFunction(() =>
    /event_type/.test(document.querySelector(".monaco-editor .view-lines")?.textContent ?? ""));
});

await test("feature board exposes concrete status, evidence, and gaps", async () => {
  await page.click("#status-features");
  const board = page.getByRole("dialog", { name: "Quackpad feature board" });
  await board.waitFor();
  assert.match(await board.textContent(), /System MCP and self-dispatch[\s\S]*partial/);
  assert.match(await board.textContent(), /Review notes and result evidence[\s\S]*partial/);
  assert.match(await board.textContent(), /Persistent pad workspace[\s\S]*in progress/);
  assert.match(await board.textContent(), /Revocable read links[\s\S]*in progress/);
  assert.match(await board.textContent(), /Shared canvas[\s\S]*partial/);
  assert.match(await board.textContent(), /Local Ollama line fix[\s\S]*in progress/);
  assert.match(await board.textContent(), /DuckLake history[\s\S]*in progress/);
  assert.match(await board.textContent(), /Native Quackapi control plane[\s\S]*partial/);
  assert.match(await board.textContent(), /\/mixtape[\s\S]*planned/);
  assert.match(await board.textContent(), /Extension provider workflows[\s\S]*in progress/);
  assert.match(await board.textContent(), /FastAPI comparison[\s\S]*implemented/);
  assert.match(await board.textContent(), /Embeddings and semantic retrieval[\s\S]*planned/);
  assert.match(await board.textContent(), /PAD-002 · Weighted extension install[\s\S]*planned/);
  assert.match(await board.textContent(), /PAD-025 · Run-scope semantics — decision needed[\s\S]*planned/);
  assert.match(await board.textContent(), /PAD-035 · Session truth from agent_data[\s\S]*partial/);
  assert.match(await board.textContent(), /Terminal mode pad[\s\S]*planned/);
  assert.equal(await board.locator(".feature-card h3").evaluateAll((titles) => titles.filter((title) => /^PAD-\d{3}/.test(title.textContent ?? "")).length), 35);
  const statuses = await board.locator(".feature-card").evaluateAll((cards) => cards.map((card) => card.getAttribute("data-status")));
  assert.ok(statuses.every((status) => ["implemented", "in progress", "partial", "planned"].includes(status)), statuses.join(", "));
  assert.ok(await board.locator("text=Evidence:").count());
  assert.ok(await board.locator("text=Gap:").count());
  await page.click("#feature-board-close");
  await board.waitFor({ state: "hidden" });
});

await test("Cmd+L repairs only the current line and one undo restores it", async () => {
  const original = "select 1;\nseect 24;\nselect 3;";
  const lintsBefore = await page.evaluate(() => window.__mock.lints);
  await setText(original);
  await page.waitForFunction((text) => window.__mock.files.page === text, original);
  await page.waitForFunction((before) => window.__mock.lints > before, lintsBefore);
  await page.evaluate(() => (window.__mock.repairReplacement = "select 24;"));
  await page.keyboard.press(TOP);
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Home");
  await page.keyboard.press(`${MOD}+L`);
  const repaired = "select 1;\nselect 24;\nselect 3;";
  await page.waitForFunction((text) => window.__mock.files.page === text, repaired);
  const call = await page.evaluate(() => window.__mock.repairCalls.at(-1));
  assert.equal(call.sql, "seect 24;");
  assert.equal(call.canvas_id, null);
  assert.equal(call.revision, null);
  assert.ok(call.diagnostics.some((message) => message.includes("Parser Error")), call.diagnostics.join(" | "));
  await page.keyboard.press(`${MOD}+Z`);
  await page.waitForFunction((text) => window.__mock.files.page === text, original);
  await page.evaluate(() => (window.__mock.repairReplacement = null));
});

await test("Cmd+L keeps a nonempty selection as the exact repair scope", async () => {
  const original = "select 1 + broken;\nselect 2;";
  await setText(original);
  await page.waitForFunction((text) => window.__mock.files.page === text, original);
  await page.evaluate(() => (window.__mock.repairReplacement = "2"));
  await page.keyboard.press(TOP);
  await page.keyboard.press("Home");
  for (let i = 0; i < "select 1 + ".length; i++) await page.keyboard.press("ArrowRight");
  for (let i = 0; i < "broken".length; i++) await page.keyboard.press("Shift+ArrowRight");
  await page.keyboard.press(`${MOD}+L`);
  await page.waitForFunction(() => window.__mock.files.page === "select 1 + 2;\nselect 2;");
  assert.equal(await page.evaluate(() => window.__mock.repairCalls.at(-1).sql), "broken");
  await page.evaluate(() => (window.__mock.repairReplacement = null));
});

await test("a repair returned after another edit is review-only until explicitly applied", async () => {
  const original = "seect 24;\nselect 2;";
  await setText(original);
  await page.waitForFunction((text) => window.__mock.files.page === text, original);
  await page.evaluate(() => {
    window.__mock.repairReplacement = "select 24;";
    window.__mock.repairDelayMs = 300;
  });
  await page.keyboard.press(TOP);
  await page.keyboard.press("Home");
  await page.keyboard.press(`${MOD}+L`);
  await page.waitForTimeout(50);
  await page.keyboard.press(BOTTOM);
  await page.keyboard.insertText("\n-- keep this edit");
  await page.waitForSelector("#repair-notice.stale");
  assert.match(await page.textContent("#repair-notice"), /stale suggestion/);
  assert.match(await editorText(), /seect 24/);
  await page.click("#repair-notice button:has-text('Apply suggestion')");
  await page.waitForFunction(() => window.__mock.files.page === "select 24;\nselect 2;\n-- keep this edit");
  await page.evaluate(() => {
    window.__mock.repairDelayMs = 0;
    window.__mock.repairReplacement = null;
  });
});

await test("an Ollama failure is visible and leaves SQL unchanged", async () => {
  const original = "select needs_help;";
  await setText(original);
  await page.waitForFunction((text) => window.__mock.files.page === text, original);
  await page.evaluate(() => (window.__mock.failNextRepair = 1));
  await page.keyboard.press(TOP);
  await page.keyboard.press(`${MOD}+L`);
  await page.waitForSelector("#repair-notice.error");
  assert.match(await page.textContent("#repair-notice"), /Ollama is unavailable/);
  assert.equal(await page.evaluate(() => window.__mock.files.page), original);
});

// ---------- canvases ----------

let canvasId;

await test("creates a canvas and autosaves with an increasing revision", async () => {
  await page.click("#canvas-new");
  await page.waitForSelector(".tab.active");
  canvasId = await page.evaluate(() => Object.keys(window.__mock.canvases)[0]);
  assert.ok(canvasId, "a canvas should have been created");
  await setText("select 1 as a");
  await page.waitForFunction(
    (id) => window.__mock.canvases[id]?.sql === "select 1 as a" && window.__mock.canvases[id]?.revision === 2,
    canvasId,
  );
});

await test("Shift+Cmd+Down selects to the pad end without focusing results", async () => {
  const sql = "select 1;\nselect 2;\nselect 3;";
  await setText(sql);
  await page.waitForFunction(({ id, sql }) => window.__mock.canvases[id]?.sql === sql, { id: canvasId, sql });
  await page.keyboard.press(TOP);
  await page.keyboard.press(SELECT_BOTTOM);
  await draftAgentRequest();
  await page.waitForSelector("#message-draft:not([hidden])");
  assert.equal(await page.textContent("#message-draft-source"), sql);
  assert.equal(await page.evaluate(() => document.activeElement?.id), "message-recipient", "selection should open the message draft, not move focus to results");
  await page.click("#runs-close");
});

await test("agent-created pads appear without focus theft and exact IDs open existing tabs", async () => {
  const activeBefore = await page.locator(".tab.active").getAttribute("title");
  const external = await page.evaluate(() => {
    const id = "7d7e31dc-d0a1-4c30-82d8-4de3a45a76ce";
    const sql = Array.from({ length: 100 }, (_, i) => `select ${i + 1} as statement_${i + 1};`).join("\n");
    window.__mock.canvases[id] = { id, title: "Agent 100 statements", sql, revision: 1, content_hash: "agent-100", author: "agent", updated_at: new Date().toISOString() };
    window.__mock.canvasRevisions[id] = { 1: sql };
    window.__mock.canvasRevisionHashes[id] = { 1: "agent-100" };
    window.__mock.canvasRuns[id] = [];
    window.__mock.canvasReviews[id] = [];
    window.__mock.canvasProposals[id] = [];
    window.__mock.canvasMessages[id] = [];
    window.__mock.canvasAcknowledgements[id] = [];
    window.__mock.emit("canvas-changed", { id });
    return { id, count: Object.keys(window.__mock.canvases).length };
  });
  await page.waitForTimeout(50);
  assert.equal(await page.locator(".tab.active").getAttribute("title"), activeBefore, "catalog refresh must not steal focus");

  await page.click("#canvas-catalog-toggle");
  await page.waitForSelector("#canvas-catalog:not([hidden])");
  await page.waitForSelector('.canvas-catalog-open[title="7d7e31dc-d0a1-4c30-82d8-4de3a45a76ce"]');
  await page.fill(".canvas-id-input", external.id);
  await page.click('.canvas-open-form button[type="submit"]');
  await page.waitForFunction(() => document.querySelector(".tab.active")?.title?.startsWith("Agent 100 statements"));
  await page.waitForFunction(() => document.querySelector(".monaco-editor .view-lines")?.textContent?.includes("statement_1"));
  assert.equal(await page.evaluate((id) => window.__mock.canvases[id].sql.split("\n").length, external.id), 100);
  assert.match(await editorText(), /select 1 as statement_1/);
  assert.equal(await page.evaluate(() => Object.keys(window.__mock.canvases).length), external.count, "opening by ID must not create a pad");

  await page.click("#canvas-catalog-toggle");
  await page.fill(".canvas-id-input", canvasId);
  await page.click('.canvas-open-form button[type="submit"]');
  await page.waitForFunction((title) => document.querySelector(".tab.active")?.title === title, activeBefore);
  assert.equal(await page.evaluate(() => Object.keys(window.__mock.canvases).length), external.count);
  assert.equal(await page.evaluate(() => window.__mock.canvasFocusCalls.at(-1)), canvasId, "opening an existing tab by ID should focus that exact pad");

  await page.click("#canvas-catalog-toggle");
  await page.fill(".canvas-id-input", "unknown-pad-id");
  await page.click('.canvas-open-form button[type="submit"]');
  await page.waitForFunction(() => /Unknown canvas: unknown-pad-id/.test(document.getElementById("status-left").textContent));
  assert.equal(await page.evaluate(() => Object.keys(window.__mock.canvases).length), external.count, "an unknown ID must not create an empty pad");
  await page.click("#canvas-catalog-toggle");
});

await test("pad links open the stable pad identity and Cmd+R flushes before copying", async () => {
  await setText("select 'link handoff'");
  await page.keyboard.press(`${MOD}+R`);
  await page.waitForFunction(() => /read link copied/.test(document.getElementById("status-left").textContent));
  const copied=await page.evaluate(()=>navigator.clipboard.readText());
  assert.match(copied,new RegExp(`/s/${canvasId}$`));
  await page.click("#canvas-catalog-toggle");
  await page.fill(".canvas-id-input",copied);
  await page.click('.canvas-open-form button[type="submit"]');
  await page.waitForFunction((id)=>document.querySelector(".tab.active")?.getAttribute("title")?.startsWith("Canvas") && window.__mock.canvases[id].sql==="select 'link handoff'",canvasId);
  assert.match(await editorText(),/link handoff/);
});

await test("an edit made during autosave is saved as the next revision", async () => {
  await page.evaluate(() => (window.__mock.saveDelayMs = 300));
  await setText("select 'first'");
  await page.waitForFunction((id) => window.__mock.canvasSaveCalls.some((call) => call.id === id && call.sql === "select 'first'"), canvasId);
  await setText("select 'newer'");
  await page.waitForFunction((id) => window.__mock.canvases[id].sql === "select 'newer'", canvasId);
  const calls = await page.evaluate((id) => window.__mock.canvasSaveCalls.filter((call) => call.id === id).map((call) => call.sql), canvasId);
  assert.deepEqual(calls.slice(-2), ["select 'first'", "select 'newer'"]);
  await page.evaluate(() => (window.__mock.saveDelayMs = 0));
});

await test("a failed save prevents running unsaved SQL", async () => {
  const before = await page.evaluate((id) => window.__mock.canvasRuns[id].length, canvasId);
  await page.evaluate(() => (window.__mock.failNextSave = 1));
  await setText("select 'must not run'");
  await page.keyboard.press(`${MOD}+Enter`);
  await page.waitForFunction(() => /Save failed/.test(document.getElementById("status-left").textContent));
  assert.equal(await page.evaluate((id) => window.__mock.canvasRuns[id].length, canvasId), before);
  await page.keyboard.press(`${MOD}+S`);
  await page.waitForFunction((id) => window.__mock.canvases[id].sql === "select 'must not run'", canvasId);
});

await test("a save conflict preserves both texts; Keep mine resolves it", async () => {
  await setText("select 'mine'");
  await page.waitForFunction((id) => window.__mock.canvases[id].sql === "select 'mine'", canvasId);

  // Someone else's save lands while we are still editing (dirty): the model
  // must not be touched, only a notice shown.
  await setText("select 'mine v2'");
  await page.waitForFunction(() => (document.querySelector(".monaco-editor .view-lines")?.textContent ?? "").replace(/\u00a0/g, " ").includes("mine v2"));
  await page.evaluate((id) => window.__mock.remoteSave(id, "select 'theirs'"), canvasId);
  await page.waitForFunction(() => /changed elsewhere/.test(document.getElementById("status-left").textContent));
  let mine = await editorText();
  assert.match(mine, /mine v2/);

  // The debounced autosave now conflicts, since our expected revision is stale.
  await page.waitForSelector("#canvas-conflict:not([hidden])");
  assert.equal(await page.$eval(".conflict-theirs", (e) => e.hidden), true);
  await page.click(".view-theirs");
  const theirsText = await page.textContent(".conflict-theirs");
  assert.match(theirsText, /theirs/);
  mine = await editorText();
  assert.match(mine, /mine v2/, "local edit must still be there while the conflict is unresolved");

  await page.click(".keep-mine");
  await page.waitForSelector("#canvas-conflict", { state: "hidden" });
  await page.waitForFunction((id) => window.__mock.canvases[id].sql === "select 'mine v2'", canvasId);
});

await test("run history is revision-bound: stale entries are guarded, fresh ones can be approved", async () => {
  await page.click("#status-runs");
  await page.waitForSelector("#runs-panel:not([hidden])");
  await setText("select 42 as z");
  await page.waitForFunction((id) => window.__mock.canvases[id].sql === "select 42 as z", canvasId);
  await canvasRunKey(canvasId);
  await page.waitForSelector(".run-row");
  assert.equal((await page.$$(".run-row")).length, 1);
  assert.equal(await page.$eval(".run-approve", (b) => b.disabled), false);

  // Edit again without rerunning: the canvas moves to a new revision, so the
  // existing history entry is now stale and cannot be approved.
  await setText("select 42 as z, 1 as extra");
  await page.waitForFunction((id) => window.__mock.canvases[id].sql === "select 42 as z, 1 as extra", canvasId);
  await page.waitForSelector(".run-row.stale");
  assert.equal(await page.$eval(".run-approve", (b) => b.textContent), "stale");
  assert.equal(await page.$eval(".run-approve", (b) => b.disabled), true);

  // Running again at the current revision produces an approvable entry.
  await canvasRunKey(canvasId);
  await page.waitForFunction(() => document.querySelectorAll(".run-row").length === 2);
  await page.click(".run-row:first-child .run-approve");
  await page.waitForFunction(() => document.querySelector(".run-row:first-child .run-approve")?.textContent === "Revision approved");
  assert.equal(await page.$eval(".run-row:first-child .run-approve", (b) => b.disabled), true);
});

await test("returning to a pad restores its last result without rerunning SQL", async () => {
  const before = await page.evaluate(() => window.__mock.runs.length);
  await page.click("#canvas-new");
  await page.evaluate((id) => window.__mock.emit("canvas-focused", { id }), canvasId);
  await page.waitForFunction(() => document.querySelector(".tab.active")?.title?.startsWith("Canvas"));
  await page.waitForSelector('.grid-body .grid-cell[data-r="0"][data-c="0"]');
  assert.equal(await page.evaluate(() => window.__mock.runs.length), before);
});

await test("the mock rejects stale and forged approvals", async () => {
  const run = await page.evaluate((id) => window.__mock.canvasRuns[id].at(-1), canvasId);
  const forged = await page.evaluate(async ({ id, revision }) => {
    try { await window.__mock.approve(id, revision, "forged"); return "accepted"; }
    catch (e) { return String(e); }
  }, { id: canvasId, revision: run.revision });
  assert.match(forged, /hash does not match/);
  await page.evaluate((id) => window.__mock.remoteSave(id, "select 'new head'"), canvasId);
  const stale = await page.evaluate(async ({ id, revision, hash }) => {
    try { await window.__mock.approve(id, revision, hash); return "accepted"; }
    catch (e) { return String(e); }
  }, { id: canvasId, revision: run.revision, hash: run.diff_hash });
  assert.match(stale, /changed/);
});

await test("source rewrite review shows exact evidence and stale proposals cannot be approved", async () => {
  await setText("select replacement_sql from source_table");
  await page.waitForFunction((id) => window.__mock.canvases[id].sql === "select replacement_sql from source_table", canvasId);
  const proposalId = await page.evaluate((id) => {
    const c = window.__mock.canvases[id];
    const proposal = {
      id: `p${Date.now()}`, canvas_id: id,
      source: { repo: "acme/warehouse", ref: "refs/heads/review", path: "models/orders.sql", blob_hash: "blob123", span_start: 120, span_end: 164 },
      original_sql: "select legacy_sql from source_table",
      replacement_sql: c.sql,
      replacement_revision: c.revision,
      replacement_hash: c.content_hash,
      diff_text: "-select legacy_sql from source_table\n+select replacement_sql from source_table",
      diff_hash: "diff123", pr_url: "https://example.test/pr/7", head_sha: "head789",
      proposer: "review-agent", created_at: new Date().toISOString(), original_loc: 1, replacement_loc: 1, approvals: [],
    };
    window.__mock.canvasProposals[id].push(proposal);
    window.__mock.emit("canvas-changed", { id });
    return proposal.id;
  }, canvasId);
  await page.waitForSelector(`.proposal[data-proposal-id="${proposalId}"]`);
  const card = page.locator(`.proposal[data-proposal-id="${proposalId}"]`);
  assert.match(await card.textContent(), /acme\/warehouse@refs\/heads\/review · models\/orders\.sql · bytes 120–164/);
  assert.equal(await card.locator(".proposal-original").textContent(), "select legacy_sql from source_table");
  assert.equal(await card.locator(".proposal-replacement").textContent(), "select replacement_sql from source_table");
  assert.equal(await card.locator(".proposal-diff").textContent(), "-select legacy_sql from source_table\n+select replacement_sql from source_table");
  await card.locator(".proposal-approve").click();
  await page.waitForFunction((id) => document.querySelector(`.proposal[data-proposal-id="${id}"] .proposal-approve`)?.textContent === "Rewrite approved", proposalId);

  await page.evaluate((id) => window.__mock.remoteSave(id, "select changed_after_review"), canvasId);
  await page.waitForSelector(`.proposal[data-proposal-id="${proposalId}"].stale`);
  assert.equal(await card.locator(".proposal-approve").isDisabled(), true);
  const rejected = await page.evaluate(async ({ id, proposalId }) => {
    const p = window.__mock.canvasProposals[id].find((candidate) => candidate.id === proposalId);
    try { await window.__mock.approveProposal(p.id, p.diff_hash, p.head_sha); return "accepted"; }
    catch (e) { return String(e); }
  }, { id: canvasId, proposalId });
  assert.match(rejected, /changed since this proposal/);
});

await test("runs use UTF-16 offsets against the exact stored revision", async () => {
  const sql = "select '𝄞';\n--# only positive rows\nselect boom;\nselect 3";
  await setText(sql);
  await page.waitForFunction(({ id, sql }) => window.__mock.canvases[id].sql === sql, { id: canvasId, sql });
  await page.waitForSelector(".instruction-line");
  await page.keyboard.press(TOP);
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Home");
  await page.keyboard.press("Shift+End");
  await canvasRunKey(canvasId);
  const sent = await page.evaluate((id) => {
    const run = window.__mock.canvasRuns[id].at(-1);
    return { sql: run.sql, start: run.start, expected: window.__mock.canvases[id].sql.indexOf("--#") };
  }, canvasId);
  assert.match(sent.sql, /--# only positive rows/);
  assert.match(sent.sql, /select boom;/);
  assert.equal(sent.start, sent.expected, "selection offsets must count the astral character as two UTF-16 units");
});

await test("command palette drafts and sends an exact revision-bound agent request", async () => {
  const sql = "select '𝄞';\n--# explain the selected query\nselect 7 as seven;";
  await setText(sql);
  await page.waitForFunction(({ id, sql }) => window.__mock.canvases[id].sql === sql, { id: canvasId, sql });
  const runsBefore = await page.evaluate((id) => window.__mock.canvasRuns[id].length, canvasId);
  await page.keyboard.press(TOP);
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("ArrowDown");
  await page.keyboard.press("Home");
  await page.keyboard.press("Shift+End");
  await draftAgentRequest();
  await page.waitForSelector("#message-draft:not([hidden])");
  assert.equal(await page.textContent("#message-draft-source"), "select 7 as seven;");
  const expectedStart = sql.indexOf("select 7");
  assert.match(await page.textContent("#message-draft-meta"), new RegExp(`UTF-16 ${expectedStart}–${sql.length}`));
  await page.fill("#message-recipient", "agent-session-17");
  await page.fill("#message-body", "Explain whether this can use the existing relation.");
  await page.click("#message-send");
  await page.waitForSelector(".canvas-message");
  const message = await page.evaluate((id) => window.__mock.canvasMessages[id].at(-1), canvasId);
  const canvas = await page.evaluate((id) => window.__mock.canvases[id], canvasId);
  assert.equal(message.revision, canvas.revision);
  assert.equal(message.content_hash, canvas.content_hash);
  assert.equal(message.start_utf16, expectedStart, "message offsets must use UTF-16 code units");
  assert.equal(message.end_utf16, sql.length);
  assert.equal(message.selection_sql, "select 7 as seven;");
  assert.equal(message.author, "human");
  assert.equal(message.recipient, "agent-session-17");
  assert.equal(await page.evaluate((id) => window.__mock.canvasRuns[id].length, canvasId), runsBefore, "drafting must not execute SQL");
  assert.match(await page.textContent(".canvas-message"), /human → agent-session-17 · rev \d+ .* · current/);
  assert.match(await page.textContent(".canvas-message"), /Awaiting agent/);

  await page.evaluate(async ({ id, message }) => window.__mock.ackInstruction(
    id, message.revision, message.content_hash, message.start_utf16, message.end_utf16,
    message.id, "Updated the pad with the requested SQL.", "agent"), { id: canvasId, message });
  await page.waitForFunction(() => document.querySelector(".canvas-message .message-meta")?.textContent?.includes("✓ Seen by agent"));
  assert.match(await page.textContent(".canvas-message .message-ack"), /Updated the pad/);
  assert.equal(await page.locator("#canvas-strip .tab-request-check").count(),1);

  const forged = await page.evaluate(async ({ id, revision, start, end }) => {
    try { await window.__mock.sendMessage(id, revision, "forged", start, end, undefined, "agent", "forged source"); return "accepted"; }
    catch (e) { return String(e); }
  }, { id: canvasId, revision: message.revision, start: message.start_utf16, end: message.end_utf16 });
  assert.match(forged, /hash does not match/);
});

await test("instruction acknowledgements show actor and become visibly stale", async () => {
  const source = await page.evaluate((id) => window.__mock.canvases[id], canvasId);
  const start = source.sql.indexOf("--#");
  const end = source.sql.indexOf("\n", start);
  const ack = await page.evaluate(async ({ id, revision, hash, start, end }) =>
    window.__mock.ackInstruction(id, revision, hash, start, end, null, "Checked the join key and documented the assumption.", "agent"),
  { id: canvasId, revision: source.revision, hash: source.content_hash, start, end });
  await page.waitForSelector(`.instruction-ack[data-ack-id="${ack.id}"]`);
  const card = page.locator(`.instruction-ack[data-ack-id="${ack.id}"]`);
  assert.match(await card.textContent(), /agent · rev \d+ .* · current/);
  assert.equal(await card.locator(".ack-source").textContent(), "--# explain the selected query");
  assert.match(await card.locator(".ack-note").textContent(), /Checked the join key/);

  const rejected = await page.evaluate(async ({ id, revision, start, end }) => {
    try { await window.__mock.ackInstruction(id, revision, "forged", start, end, null, "claimed work", "agent"); return "accepted"; }
    catch (e) { return String(e); }
  }, { id: canvasId, revision: source.revision, start, end });
  assert.match(rejected, /hash does not match/);

  await page.evaluate((id) => window.__mock.remoteSave(id, "--# replacement instruction\nselect 8"), canvasId);
  await page.waitForSelector(`.instruction-ack[data-ack-id="${ack.id}"].stale`);
  assert.match(await card.textContent(), /stale/);
  await page.waitForSelector(".canvas-message.stale");
});

await test("failed runs form a revision-bound inbox and only draft follow-up work", async () => {
  await setText("--# diagnose this failure\nselect boom;");
  await page.waitForFunction((id) => window.__mock.canvases[id].sql.includes("select boom"), canvasId);
  await canvasRunKey(canvasId);
  await page.waitForSelector(".failed-run");
  const failed = page.locator(".failed-run").first();
  assert.match(await failed.textContent(), /requested by human · remote/);
  assert.match(await failed.locator(".failed-run-sql").textContent(), /select boom/);
  const runCount = await page.evaluate((id) => window.__mock.canvasRuns[id].length, canvasId);
  await failed.locator(".failed-run-draft").click();
  assert.match(await page.textContent("#message-draft-meta"), /run r\d+/);
  await page.fill("#message-recipient", "debug-agent");
  await page.click("#message-send");
  await page.waitForFunction((id) => window.__mock.canvasMessages[id].at(-1)?.recipient === "debug-agent", canvasId);
  const link = await page.evaluate((id) => ({ message: window.__mock.canvasMessages[id].at(-1), run: window.__mock.canvasRuns[id].at(-1) }), canvasId);
  assert.equal(link.message.run_id, link.run.id);
  assert.equal(link.message.revision, link.run.revision);
  assert.equal(link.message.content_hash, link.run.diff_hash);
  assert.equal(await page.evaluate((id) => window.__mock.canvasRuns[id].length, canvasId), runCount, "sending a follow-up must not retry the run");
});

await test("a result that finishes after the canvas changes is shown only as stale", async () => {
  await setText("select 'old revision'");
  await page.waitForFunction((id) => window.__mock.canvases[id].sql === "select 'old revision'", canvasId);
  await page.evaluate(() => (window.__mock.runDelayMs = 500));
  await page.keyboard.press(`${MOD}+Enter`);
  await page.waitForFunction((id) => window.__mock.canvasRuns[id].at(-1)?.state === "pending", canvasId);
  await page.evaluate((id) => window.__mock.remoteSave(id, "select 'new revision'"), canvasId);
  await page.waitForFunction((id) => window.__mock.canvasRuns[id].at(-1)?.state === "succeeded", canvasId);
  await page.waitForTimeout(1000);
  const staleStatus = await page.textContent("#status-left");
  assert.match(staleStatus, /Stale result/);
  assert.match(await page.textContent(".grid-message"), /save and rerun/);
  assert.equal(await page.$eval(".grid-scroller", (grid) => grid.hidden), true, "the old result grid must be hidden");
  const ran = await page.evaluate((id) => window.__mock.canvasRuns[id].at(-1).sql, canvasId);
  assert.equal(ran, "select 'old revision'", "the run must keep the stored revision it named");
  await page.evaluate(() => (window.__mock.runDelayMs = 0));
});

await test("Cmd+. cancels the exact canvas run and not the next one", async () => {
  await setText("select 'cancel me'");
  await page.waitForFunction((id) => window.__mock.canvases[id].sql === "select 'cancel me'", canvasId);
  await page.evaluate(() => (window.__mock.runDelayMs = 1000));
  const beforeGeneric = await page.evaluate(() => window.__mock.cancels);
  await page.keyboard.press(`${MOD}+Enter`);
  await page.waitForFunction((id) => window.__mock.canvasRuns[id].at(-1)?.state === "pending", canvasId);
  const cancelledId = await page.evaluate((id) => window.__mock.canvasRuns[id].at(-1).id, canvasId);
  await page.keyboard.press(`${MOD}+Period`);
  await page.waitForFunction(({ id, runId }) => window.__mock.canvasRuns[id].find((run) => run.id === runId)?.state === "cancelled", { id: canvasId, runId: cancelledId });
  assert.equal(await page.evaluate(() => window.__mock.cancels), beforeGeneric, "canvas cancellation must not use the untargeted query cancel");
  await page.evaluate(() => (window.__mock.runDelayMs = 0));
  await setText("select 'next run'");
  await page.waitForFunction((id) => window.__mock.canvases[id].sql === "select 'next run'", canvasId);
  await canvasRunKey(canvasId);
  assert.equal(await page.evaluate((id) => window.__mock.canvasRuns[id].at(-1).state, canvasId), "succeeded");
});

await test("a canvas-focused event opens and activates a canvas created elsewhere", async () => {
  const focusCallsBefore = await page.evaluate(() => window.__mock.canvasFocusCalls.length);
  const otherId = await page.evaluate(() => {
    const id = `agent${Date.now()}`;
    window.__mock.canvases[id] = { id, title: "Agent canvas", sql: "select 'from agent'", revision: 1, content_hash: "agent", updated_at: new Date().toISOString() };
    window.__mock.canvasRevisions[id] = { 1: "select 'from agent'" };
    window.__mock.canvasRuns[id] = [];
    window.__mock.canvasReviews[id] = [];
    window.__mock.canvasProposals[id] = [];
    return id;
  });
  await page.evaluate((id) => window.__mock.emit("canvas-focused", { id }), otherId);
  await page.waitForFunction(() => document.querySelector(".tab.active")?.title?.startsWith("Agent canvas"));
  await page.waitForFunction(() => (document.querySelector(".monaco-editor .view-lines")?.textContent ?? "").includes("from"));
  const text = await editorText();
  assert.match(text, /from agent/);
  assert.equal(await page.evaluate(() => window.__mock.canvasFocusCalls.length), focusCallsBefore, "an agent focus event must not be re-attributed to the human");
});

await test("an agent focus closes old and empty tabs, keeps the pads, and marks the focused tab", async () => {
  const p = await browser.newPage({ viewport: { width: 1200, height: 800 } });
  try {
    await p.clock.install();
    await p.goto(`http://localhost:${PORT}/`);
    await p.waitForFunction(() => document.getElementById("status-left").textContent.includes("Connected"));
    const seed = (id, title, sql, ageMs = 0) => p.evaluate(({ id, title, sql, ageMs }) => {
      const m = window.__mock;
      m.canvases[id] = { id, title, sql, revision: 1, content_hash: id, author: "agent", updated_at: new Date(Date.now() - ageMs).toISOString() };
      m.canvasRevisions[id] = { 1: sql }; m.canvasRuns[id] = []; m.canvasReviews[id] = []; m.canvasProposals[id] = [];
    }, { id, title, sql, ageMs });
    const focus = async (id, title) => {
      await p.evaluate((id) => window.__mock.emit("canvas-focused", { id }), id);
      await p.waitForFunction((title) => document.querySelector("#canvas-strip .tab.active")?.title.startsWith(title), title);
    };
    const titles = () => p.$$eval("#canvas-strip .tab > span:first-child", (spans) => spans.map((s) => s.textContent));

    await seed("old", "Old session pad", "select 'old'", 3 * 24 * 3600e3);
    await seed("fresh", "Fresh pad", "select 'fresh'");
    await seed("empty", "Canvas 9", "");
    await focus("old", "Old session pad");
    await focus("fresh", "Fresh pad");
    await focus("empty", "Canvas 9");
    assert.deepEqual(await titles(), ["Old session pad", "Fresh pad", "Canvas 9"], "tabs brought up just now are current");

    // Half a day later only "Fresh pad" was saved again; then an agent focuses a new pad.
    await p.clock.fastForward("13:00:00");
    await p.evaluate(() => { window.__mock.canvases.fresh.updated_at = new Date().toISOString(); window.__mock.emit("canvas-changed", { id: "fresh" }); });
    await seed("target", "Agent focus target", "select 'target'");
    await focus("target", "Agent focus target");
    await p.waitForFunction(() => document.querySelectorAll("#canvas-strip .tab").length === 2);
    assert.deepEqual(await titles(), ["Fresh pad", "Agent focus target"]);
    assert.deepEqual(await p.evaluate(() => ["old", "empty"].filter((id) => id in window.__mock.canvases)), ["old", "empty"], "closing a tab never deletes its pad");
    await p.click("#canvas-catalog-toggle");
    const listed = await p.$$eval(".canvas-catalog-open", (rows) => rows.map((r) => r.textContent));
    assert.ok(listed.some((t) => t.startsWith("Old session pad")) && listed.some((t) => t.startsWith("Canvas 9")), "closed pads stay under Open pad");
    await p.click("#canvas-catalog-toggle");

    const marks = await p.$$eval("#canvas-strip .tab", (tabs) => tabs.map((t) => ({ current: t.getAttribute("aria-current"), bg: getComputedStyle(t).backgroundColor })));
    assert.deepEqual(marks.map((m) => m.current), ["false", "true"]);
    assert.notEqual(marks[1].bg, marks[0].bg, "the active tab is filled, not just outlined");

    for (let i = 0; i < 14; i++) await seed(`many${i}`, `Agent pad number ${i} with a long title`, `select ${i}`);
    for (let i = 0; i < 14; i++) await focus(`many${i}`, `Agent pad number ${i} `);
    const inView = () => p.$eval("#canvas-strip", (strip) => {
      const s = strip.getBoundingClientRect(), a = strip.querySelector(".tab.active").getBoundingClientRect();
      return { overflows: strip.scrollWidth > strip.clientWidth, inside: a.left >= s.left - 1 && a.right <= s.right + 1 };
    });
    assert.deepEqual(await inView(), { overflows: true, inside: true }, "the last focused tab, at the end of an overflowing strip, is scrolled into view");
    await focus("fresh", "Fresh pad");
    assert.deepEqual(await inView(), { overflows: true, inside: true }, "focusing the first tab scrolls back to it");
  } finally { await p.close(); }
});

await test("Review keeps result cells and pasted images with the original SQL", async () => {
  await page.click("#canvas-new");
  const sql="select 42 as answer;";
  await setText(sql);
  const padId=await page.evaluate(()=>Object.keys(window.__mock.canvases).at(-1));
  await page.waitForFunction(({id,sql})=>window.__mock.canvases[id]?.sql===sql,{id:padId,sql});
  await canvasRunKey(padId);
  await page.waitForSelector(".grid-body .grid-cell[data-r='0'][data-c='0']");
  await page.click(".grid-body .grid-cell[data-r='0'][data-c='0']");
  await page.click("#review-toggle");
  await page.click("#feedback-result");
  await page.fill("#feedback-body","This should have more than one row.");
  await page.evaluate(()=>{
    const bytes=Uint8Array.from(atob("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aX1sAAAAASUVORK5CYII="),c=>c.charCodeAt(0));
    const data=new DataTransfer();data.items.add(new File([bytes],"result.png",{type:"image/png"}));
    document.querySelector("#feedback-body").dispatchEvent(new ClipboardEvent("paste",{clipboardData:data,bubbles:true,cancelable:true}));
  });
  await page.waitForSelector("#feedback-images img");
  await page.click('#feedback-form button[type="submit"]');
  await page.waitForSelector(".feedback-card img");
  assert.match(await page.textContent(".feedback-card"),/This should have more than one row/);
  assert.match(await page.textContent(".feedback-card"),/answer/);
  assert.equal(await page.evaluate(id=>window.__mock.canvasRuns[id].length,padId),1,"feedback never executes SQL");
  await setText("select 100 as replacement;");
  await page.waitForFunction(id=>window.__mock.canvases[id].sql.includes("replacement"),padId);
  await page.waitForFunction(()=>document.querySelector(".feedback-card")?.textContent.includes("earlier SQL version"));
  assert.match(await page.textContent(".feedback-card"),/select 42 as answer/);
  await page.getByRole("button",{name:"Mark resolved",exact:true}).click();
  await page.waitForSelector(".feedback-card button");
  await page.getByRole("button",{name:"Reopen",exact:true}).waitFor();
  await page.click("#feedback-close");
  await page.context().grantPermissions(["clipboard-read","clipboard-write"]);
  await page.click(".monaco-editor .view-lines");
  await page.keyboard.press(`${MOD}+K`);
  await page.waitForFunction(()=>document.querySelector("#status-left")?.textContent.includes("Pad ID copied"));
  assert.equal(await page.evaluate(()=>navigator.clipboard.readText()),padId);
});

await test("Cmd+K turns the initial scratch editor into an agent-readable pad", async () => {
  const scratch=await browser.newPage();
  try {
    await scratch.context().grantPermissions(["clipboard-read","clipboard-write"]);
    await scratch.goto(`http://localhost:${PORT}/`);
    await scratch.waitForFunction(()=>document.getElementById("status-left").textContent.includes("Connected"));
    await scratch.click(".monaco-editor .view-lines");
    await scratch.keyboard.press(`${MOD}+A`);
    await scratch.keyboard.insertText("select 'handoff scratch';");
    await scratch.keyboard.press(`${MOD}+K`);
    await scratch.waitForFunction(()=>document.querySelector("#status-left")?.textContent.includes("Pad ID copied"));
    const id=await scratch.evaluate(()=>navigator.clipboard.readText());
    assert.equal(await scratch.evaluate(id=>window.__mock.canvases[id].sql,id),"select 'handoff scratch';");
    assert.equal(await scratch.evaluate(id=>window.__mock.canvasRuns[id].length,id),0);
  } finally {await scratch.close();}
});

await test("Agents opens four discovered chats and shows tool calls without running SQL", async () => {
  const before = await page.evaluate(() => window.__mock.runs.length);
  await page.evaluate(() => {
    window.__mock.agentSessions = Array.from({length:4}, (_,i) => ({
      source:i%2 ? "claude" : "codex", session_id:`session-${i}`,
      updated_at:`2026-09-22T19:0${i}:00Z`, project_path:`/work/project-${i}`,
      latest_request:`Investigate query ${i}`, event_count:2,
    }));
    for (const session of window.__mock.agentSessions) {
      window.__mock.agentMessages[`${session.source}:${session.session_id}`] = [
        {timestamp:session.updated_at,role:"user",type:"user",content:session.latest_request,tool_name:null,tool_input:null,tool_use_id:null,file_name:"chat.jsonl",line_number:1,project_path:session.project_path},
        {timestamp:session.updated_at,role:"tool",type:"tool_call",content:null,tool_name:"mcp__dev__sql",tool_input:'{"sql":"SELECT 42"}',tool_use_id:"call-1",file_name:"chat.jsonl",line_number:2,project_path:session.project_path},
      ];
    }
  });
  await page.click("#agent-sessions-toggle");
  await page.waitForSelector(".agent-session-choice");
  const leftBefore = await page.locator("main").evaluate((el) => el.getBoundingClientRect().width);
  const panelBefore = await page.locator("#agent-sessions-panel").evaluate((el) => el.getBoundingClientRect().width);
  assert.ok(leftBefore >= 630, `pad should keep reading room beside the schema sidebar, got ${leftBefore}px`);
  assert.ok(panelBefore <= 420, `agent pane should start compact, got ${panelBefore}px`);
  await page.setViewportSize({ width: 1600, height: 800 });
  await page.waitForFunction(() => document.querySelector("#agent-sessions-panel")?.getBoundingClientRect().width >= 400);
  const widePanel = await page.locator("#agent-sessions-panel").evaluate((el) => el.getBoundingClientRect().width);
  const handle = page.locator("#agent-sessions-resize");
  await handle.focus();
  await page.keyboard.press("ArrowLeft");
  const panelAfterKey = await page.locator("#agent-sessions-panel").evaluate((el) => el.getBoundingClientRect().width);
  assert.ok(panelAfterKey >= widePanel + 30);
  const grip = await handle.boundingBox();
  assert.ok(grip);
  await page.mouse.move(grip.x + grip.width / 2, grip.y + 100);
  await page.mouse.down();
  await page.mouse.move(grip.x - 70, grip.y + 100);
  await page.mouse.up();
  const panelAfterDrag = await page.locator("#agent-sessions-panel").evaluate((el) => el.getBoundingClientRect().width);
  assert.ok(panelAfterDrag >= panelAfterKey + 60);
  assert.equal(await page.evaluate(() => Number(localStorage.getItem("quackpad.agent-panel-width"))), Math.round(panelAfterDrag));
  await page.setViewportSize({ width: 1200, height: 800 });
  assert.equal(await page.locator(".agent-session-choice").count(),4);
  for (let i=0;i<4;i++) await page.locator(".agent-session-choice").nth(i).click();
  assert.equal(await page.locator("#agent-session-tabs [role=tab]").count(),4);
  assert.equal(await page.locator("#agent-session-filters [data-filter=queries]").getAttribute("aria-pressed"),"true");
  assert.equal(await page.locator(".agent-session-populate").count(),1);
  await page.locator(".agent-session-populate").click();
  await page.waitForFunction(()=>Object.values(window.__mock.canvases).some(c=>c.sql === "SELECT 42"));
  assert.equal(await page.evaluate(() => window.__mock.runs.length),before);
  await page.locator("#agent-session-filters [data-filter=tools]").click();
  assert.match(await page.textContent("#agent-session-messages"),/mcp__dev__sql/);
  assert.match(await page.textContent("#agent-session-messages"),/SELECT 42/);
  assert.equal(await page.evaluate(() => window.__mock.runs.length),before);
  await page.click("#agent-sessions-close");
});

await test("extension browser groups indexed functions with signatures and loaded state", async () => {
  await page.click("#extension-browser-toggle");
  await page.waitForSelector(".extension-browser-choice");
  await page.fill("#extension-browser-search","h3_latlng");
  assert.equal(await page.locator(".extension-browser-choice").count(),1);
  await page.locator(".extension-browser-choice").click();
  await page.waitForFunction(()=>document.querySelector("#extension-browser-detail")?.textContent?.includes("installed, not loaded"));
  assert.match(await page.textContent("#extension-browser-detail"),/h3_latlng_to_cell\(lat DOUBLE, lng DOUBLE, resolution INTEGER\)/);
  assert.match(await page.textContent("#extension-browser-detail"),/ext_catalog_clean is unavailable/);
  await page.click("#extension-browser-close");
});

await test("a short cell viewer stays compact and inside the visible grid", async () => {
  await page.click("#canvas-new");
  const sql = "select '" + "wide column ".repeat(25) + "'";
  await setText(sql);
  await page.waitForFunction((sql) => Object.values(window.__mock.canvases).some((c) => c.sql === sql), sql);
  const id = await page.evaluate((sql) => Object.values(window.__mock.canvases).find((c) => c.sql === sql).id, sql);
  await canvasRunKey(id);
  await page.locator('.grid-body .grid-cell[data-r="0"][data-c="1"]').dblclick();
  await page.waitForSelector(".grid-inline-detail");
  const detail = await page.locator(".grid-inline-detail").boundingBox();
  const grid = await page.locator(".grid-scroller").boundingBox();
  assert.ok(detail.height < 100, "one-line values must not reserve a large blank panel");
  assert.ok(detail.x >= grid.x && detail.x + detail.width <= grid.x + grid.width,
    "a right-hand cell's viewer must remain visible");
  assert.equal(await page.locator(".grid-viewer-body").textContent(), "NULL");
  assert.ok(await page.locator(".grid-viewer-body").evaluate((body) => {
    const style = getComputedStyle(body);
    return body.clientHeight - parseFloat(style.paddingTop) - parseFloat(style.paddingBottom) >= parseFloat(style.lineHeight);
  }), "the compact viewer must still show a complete text line");
  await page.keyboard.press("Escape");
  await page.locator('.grid-body .grid-cell[data-r="0"][data-c="0"]').dblclick();
  assert.equal(await page.locator(".grid-viewer-body").textContent(), sql);
  assert.ok(await page.locator(".grid-viewer-body").evaluate((body) => {
    body.scrollLeft = 100;
    return body.scrollWidth > body.clientWidth && body.scrollLeft > 0;
  }), "the full long value must be horizontally scrollable");
  await page.keyboard.press("Escape");
});

await test("agent API completion refreshes the visible result and error without rerunning SQL", async () => {
  await page.click("#canvas-new");
  const sql = "select 'external API result' as value";
  await setText(sql);
  await page.waitForFunction((sql) => Object.values(window.__mock.canvases).some((c) => c.sql === sql), sql);
  const { id, before } = await page.evaluate((sql) => {
    const c = Object.values(window.__mock.canvases).find((c) => c.sql === sql);
    window.__mock.canvasRuns[c.id].push({
      id: "external-api-success", canvas_id: c.id, revision: c.revision,
      diff_hash: c.content_hash, sql, target: "local", state: "succeeded", requested_by: "agent",
      start: null, end: null, error: null, elapsed_ms: 1, created_at: new Date().toISOString(),
      result: { columns: [{ name: "value", type: "VARCHAR", numeric: false }],
        rows: [["external API result"]], row_count: 1, truncated: false },
    });
    window.__mock.emit("canvas-changed", { id: c.id });
    return { id: c.id, before: window.__mock.runs.length };
  }, sql);
  await page.waitForFunction(() => document.querySelector('.grid-body .grid-cell[data-r="0"][data-c="0"]')?.textContent === "external API result");
  await page.evaluate((id) => {
    const previous = window.__mock.canvasRuns[id].at(-1);
    window.__mock.canvasRuns[id].push({ ...previous, id: "external-api-error", state: "failed", result: null,
      error: { message: "Catalog Error: external API failure", statement_index: 0, start: 0, end: previous.sql.length } });
    window.__mock.emit("canvas-changed", { id });
  }, id);
  await page.waitForFunction(() => document.querySelector(".grid-message")?.textContent.includes("external API failure"));
  assert.equal(await page.evaluate(() => window.__mock.runs.length), before);
});

await test("result grid preserves the right edge and compares full values", async () => {
  await page.click("#canvas-new");
  const sql = "select grid_detail_regression";
  await setText(sql);
  await page.waitForFunction((sql) => Object.values(window.__mock.canvases).some((c) => c.sql === sql), sql);
  const id = await page.evaluate((sql) => Object.values(window.__mock.canvases).find((c) => c.sql === sql).id, sql);
  await canvasRunKey(id);
  await page.evaluate((id) => {
    const run = window.__mock.canvasRuns[id].at(-1);
    const columns = Array.from({ length: 12 }, (_, c) => ({ name: `value_${c}`, type: "VARCHAR", numeric: false }));
    const value = "full cell value ".repeat(100);
    run.result = { columns, rows: [columns.map(() => value), columns.map(() => value + "2")], row_count: 2, truncated: false };
    window.__mock.emit("canvas-changed", { id });
  }, id);
  const grid = page.locator(".grid-scroller");
  await page.waitForFunction(() => document.querySelector('.grid-body .grid-cell[data-r="0"][data-c="0"]')?.textContent.includes("full cell value"));
  await grid.evaluate((el) => { el.scrollLeft = el.scrollWidth; });
  await page.waitForTimeout(50);
  await page.waitForFunction(() => document.querySelector('.grid-body .grid-cell[data-r="0"][data-c="11"]')?.textContent.includes("full cell value"));
  const atRight = await grid.evaluate((el) => el.scrollLeft);
  assert.ok(atRight > 0);

  await page.locator('.grid-head[data-c="11"]').click();
  assert.equal(await grid.evaluate((el) => el.scrollLeft), atRight, "sorting should retain the horizontal position");
  const rightCell = page.locator('.grid-body .grid-cell[data-r="0"][data-c="11"]');
  await rightCell.click();
  await page.keyboard.press("Enter");
  assert.equal(await grid.evaluate((el) => el.scrollLeft), atRight, "opening a value should retain the horizontal position");
  assert.equal(await page.locator(".grid-viewer-body").textContent(), "full cell value ".repeat(100));
  const firstViewer = page.locator(".grid-viewer-body").first();
  await firstViewer.evaluate((body) => { body.scrollLeft = 80; });
  const viewerScroll = await firstViewer.evaluate((body) => body.scrollLeft);
  await page.locator('.grid-body .grid-cell[data-r="0"][data-c="10"]').click();
  await page.keyboard.press("Enter");
  assert.equal(await page.locator(".grid-viewer-card").count(), 2, "two full values should stay open together");
  assert.equal(await page.locator(".grid-inline-detail").count(), 1, "values from one row should share a compact tray");
  assert.equal(await page.locator(".grid-viewer-body").first().evaluate((body) => body.scrollLeft), viewerScroll, "other grid interactions should preserve viewer scroll");
  assert.ok(await page.locator(".grid-viewer-body").first().evaluate((body) => body.scrollWidth > body.clientWidth));

  await page.locator(".grid-content-toggle").click();
  assert.equal(await page.locator(".grid-content-toggle").getAttribute("aria-pressed"), "true");
  await grid.evaluate((el) => { el.scrollLeft = el.scrollWidth; });
  await page.waitForTimeout(50);
  await page.locator('.grid-head[data-c="11"] .grid-col-toggle').click();
  await grid.evaluate((el) => { el.scrollLeft = el.scrollWidth; });
  await page.waitForTimeout(50);
  const fullCellText = await page.locator('.grid-body .grid-cell[data-r="0"][data-c="11"]').textContent();
  assert.equal(fullCellText, "full cell value ".repeat(100), "full mode should expose the entire cell value");
  const fullCell = page.locator('.grid-body .grid-cell[data-r="0"][data-c="11"]');
  assert.ok(await fullCell.evaluate((cell) => {
    cell.scrollTop = cell.scrollHeight;
    const reachedEnd = Math.abs(cell.scrollTop + cell.clientHeight - cell.scrollHeight) <= 1;
    cell.scrollTop = 0;
    return reachedEnd && cell.scrollWidth <= cell.clientWidth;
  }), "a full value should wrap in its cell and scroll to its last line");
  await grid.evaluate((el) => { el.scrollLeft = el.scrollWidth; });
  await page.waitForTimeout(50);

  await page.evaluate((id) => {
    const previous = window.__mock.canvasRuns[id].at(-1);
    const columns = previous.result.columns;
    const value = "refreshed full value ".repeat(100);
    window.__mock.canvasRuns[id].push({ ...previous, id: "grid-refresh", result: {
      columns, rows: [columns.map(() => value), columns.map(() => value + "2")], row_count: 2, truncated: false,
    } });
    window.__mock.emit("canvas-changed", { id });
  }, id);
  await page.waitForFunction(() => document.querySelector('.grid-body .grid-cell[data-r="0"][data-c="11"]')?.textContent.includes("refreshed full value"));
  const refreshedLeft = await grid.evaluate((el) => el.scrollLeft);
  assert.ok(refreshedLeft > 0, "same-schema refresh should retain the horizontal position");
});

await test("the full view shows long text and arrays whole, with nothing to click", async () => {
  await page.click("#canvas-new");
  const sql = "select full_view_reading";
  await setText(sql);
  await page.waitForFunction((sql) => Object.values(window.__mock.canvases).some((c) => c.sql === sql), sql);
  const id = await page.evaluate((sql) => Object.values(window.__mock.canvases).find((c) => c.sql === sql).id, sql);
  await canvasRunKey(id);
  const paragraph = "The agent read the file, ran the query and found why the result was empty. ".repeat(8);
  await page.evaluate(({ id, paragraph }) => {
    const run = window.__mock.canvasRuns[id].at(-1);
    const columns = [
      { name: "session_id", type: "VARCHAR", numeric: false },
      { name: "turns", type: "BIGINT", numeric: true },
      { name: "messages", type: "VARCHAR[]", numeric: false },
      { name: "tool_calls", type: "VARCHAR[]", numeric: false },
    ];
    const rows = [0, 1, 2].map((r) => [
      `session-${r}`, String(r),
      JSON.stringify([`you: question ${r}`, `agent: ${paragraph}`, `agent: done ${r}`]),
      JSON.stringify(Array.from({ length: 12 }, (_, i) => `Bash: step ${i} of row ${r}`)),
    ]);
    rows.push(["session-3", "3", null, JSON.stringify(["x"])]);
    rows.push(["session-4", "4", JSON.stringify(["hi"]), JSON.stringify(Array.from({ length: 60 }, (_, i) => `Bash: long step ${i}`))]);
    run.result = { columns, rows, row_count: rows.length, truncated: false };
    window.__mock.emit("canvas-changed", { id });
  }, { id, paragraph });
  await page.waitForFunction(() => document.querySelector('.grid-body .grid-cell[data-r="0"][data-c="0"]')?.textContent === "session-0");
  if (await page.locator(".grid-content-toggle").getAttribute("aria-pressed") !== "true") await page.locator(".grid-content-toggle").click();
  await page.waitForFunction(() => document.querySelector('.grid-body .grid-cell[data-r="0"][data-c="2"]')?.classList.contains("wrap"));

  const collapsedTools = page.locator('.grid-body .grid-cell[data-r="0"][data-c="3"]');
  assert.match(await collapsedTools.textContent(), /^▸ 12 items/, "later long-text columns should start collapsed to a summary");
  const shortRow = page.locator('.grid-body .grid-cell[data-r="4"][data-c="2"]');
  assert.equal(Math.round((await shortRow.boundingBox()).height), 24, "a collapsed column should not make its row taller");
  await collapsedTools.click();
  assert.match(await collapsedTools.textContent(), /^Bash: step 0/, "clicking a collapsed cell should expand its column");
  assert.ok((await shortRow.boundingBox()).height > 24, "an expanded column should count toward row height");
  await page.locator('.grid-head[data-c="3"] .grid-col-toggle').click();
  assert.match(await collapsedTools.textContent(), /^▸ 12 items/, "the header arrow should collapse the column again");
  assert.equal(await page.evaluate(() => JSON.parse(localStorage.getItem("quackpad.gridCollapsedColumns")).tool_calls), true, "the choice should persist by column name");
  await page.locator('.grid-head[data-c="3"] .grid-col-toggle').click();

  const message = page.locator('.grid-body .grid-cell[data-r="0"][data-c="2"]');
  assert.ok((await page.locator('.grid-head[data-c="0"]').boundingBox()).width <= 280, "short columns should give way to the open text column");
  const shown = await message.textContent();
  assert.ok(shown.startsWith("you: question 0\n\nagent: The agent read"), "array items should read as plain text, not quoted JSON");
  assert.ok(shown.includes(paragraph) && shown.endsWith("agent: done 0"), "every item should be shown whole");
  const clipped = await page.$$eval(".grid-body .grid-cell.wrap", (cells) =>
    cells.filter((cell) => (cell.scrollHeight > cell.clientHeight && getComputedStyle(cell).overflowY !== "auto") || cell.scrollWidth > cell.clientWidth).length);
  assert.equal(clipped, 0, "a visible cell may hold more text only if it can scroll to it");

  const box = async (r) => page.locator(`.grid-body .grid-cell[data-r="${r}"][data-c="2"]`).boundingBox();
  const [first, second] = [await box(0), await box(1)];
  assert.ok(first.height > 100, "a long row should grow to fit its text");
  const pane = await page.locator(".grid-scroller").boundingBox();
  assert.ok(first.height <= pane.height, "a row should never be taller than the results pane");
  assert.ok(Math.abs(first.y + first.height - second.y) < 1, "rows should stack without gaps or overlap");
  const scroller = await page.locator(".grid-scroller").boundingBox();
  const tools = await page.locator('.grid-body .grid-cell[data-r="0"][data-c="3"]').boundingBox();
  assert.ok(tools.x + tools.width <= scroller.x + scroller.width + 1, "long-text columns should share the visible width");
  assert.ok(first.width >= 300 && tools.width >= 300, "each long-text column should be wide enough to read");

  const scrolled = await message.evaluate((cell) => { cell.scrollTop = 40; return cell.scrollTop; });
  await message.click();
  assert.equal(await message.evaluate((cell) => cell.scrollTop), scrolled, "selecting a cell should keep its scroll position");
  assert.equal(await page.locator(".grid-inline-detail").count(), 0, "a click should not open a separate viewer");
  const aligned = async () => page.evaluate(() => [...document.querySelectorAll(".grid-head")].every((head) => {
    const cell = document.querySelector(`.grid-body .grid-cell[data-r="0"][data-c="${head.dataset.c}"]`);
    return !cell || (Math.abs(head.getBoundingClientRect().left - cell.getBoundingClientRect().left) < 1 && Math.abs(head.offsetWidth - cell.offsetWidth) < 1);
  }));
  assert.ok(await aligned(), "headers should line up with their columns");
  await page.setViewportSize({ width: 1600, height: 900 });
  await page.waitForTimeout(150);
  assert.ok(await aligned(), "headers should stay lined up after the window resizes");
  await page.setViewportSize({ width: 1200, height: 800 });
  await page.waitForTimeout(150);
  await page.locator('.grid-head[data-c="1"]').click();
  await page.locator('.grid-head[data-c="1"]').click();
  await page.waitForFunction(() => document.querySelector('.grid-body .grid-cell[data-r="0"][data-c="0"]')?.textContent === "session-4");
  assert.ok((await box(2)).height > 100, "sorting should keep each row's height with its row");

  await page.locator(".grid-content-toggle").click();
  assert.equal(await page.evaluate(() => localStorage.getItem("quackpad.gridView")), "compact", "the choice should persist");
  assert.equal(Math.round((await box(1)).height), 24, "the compact view should return to one line per row");
  await page.locator(".grid-content-toggle").click();
});

await test("the full view keeps short results at one line per row and stays fast", async () => {
  await setText("select many");
  await runKey();
  const row = await page.locator('.grid-body .grid-cell[data-r="0"][data-c="1"]').boundingBox();
  assert.equal(Math.round(row.height), 24);
  const pressed = await page.locator(".grid-content-toggle").getAttribute("aria-pressed");
  assert.equal(pressed, "true");
  await page.locator(".grid-scroller").evaluate((el) => { el.scrollTop = el.scrollHeight; });
  await page.waitForFunction(() => document.querySelector('.grid-body .grid-cell[data-r="4999"]') !== null);
});

await test("Cmd+S saves a canvas to a file, asking where the first time", async () => {
  await page.click("#canvas-new");
  const sql = "select saved_canvas";
  await setText(sql);
  await page.waitForFunction((sql) => Object.values(window.__mock.canvases).some((c) => c.sql === sql), sql);
  const fileOf = (sql) => page.evaluate((sql) => Object.values(window.__mock.canvases).find((c) => c.sql === sql).file_path ?? null, sql);
  await page.keyboard.press(`${MOD}+S`);
  await page.waitForTimeout(100);
  assert.equal(await fileOf(sql), null, "cancelling the dialog should leave the canvas unsaved");
  await page.evaluate(() => { window.__mock.nextSavePath = "/tmp/saved_canvas.sql"; });
  await page.keyboard.press(`${MOD}+S`);
  await page.waitForFunction((sql) => Object.values(window.__mock.canvases).find((c) => c.sql === sql).file_path === "/tmp/saved_canvas.sql", sql);
  await page.evaluate(() => { window.__mock.nextSavePath = null; });
});

await test("a run whose rows were dropped says so instead of showing OK", async () => {
  await page.click("#canvas-new");
  const sql = "select dropped_result";
  await setText(sql);
  await page.waitForFunction((sql) => Object.values(window.__mock.canvases).some((c) => c.sql === sql), sql);
  const id = await page.evaluate((sql) => Object.values(window.__mock.canvases).find((c) => c.sql === sql).id, sql);
  await canvasRunKey(id);
  await page.evaluate((id) => {
    const previous = window.__mock.canvasRuns[id].at(-1);
    window.__mock.canvasRuns[id].push({ ...previous, id: "dropped-run", result: null, result_dropped: true });
    window.__mock.emit("canvas-changed", { id });
  }, id);
  await page.waitForFunction(() => document.querySelector(".grid-message")?.textContent.includes("no longer kept"));
});

if (errors.length) {
  failures++;
  console.log("page errors:", errors.map(String));
}
await page.screenshot({ path: "tests/last-run.png" });
await browser.close();
server.kill();
console.log(failures ? `${failures} failed` : "all passed");
process.exit(failures ? 1 : 0);
