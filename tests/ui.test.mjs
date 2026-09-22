// Drives the built frontend (mock backend) in Chromium.
// Usage: npm run build && npm run test:ui
// First time on a machine: npx playwright install chromium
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
await new Promise((resolve, reject) => {
  server.stdout.on("data", (d) => d.toString().includes("localhost") && resolve());
  server.on("exit", (c) => reject(new Error(`preview exited ${c}`)));
  setTimeout(() => reject(new Error("preview timeout")), 20000);
});

const browser = await playwright.chromium.launch();
const page = await browser.newPage({ viewport: { width: 1200, height: 800 } });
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
// Trigger-suggest is Ctrl+Space everywhere: CtrlCmd+Space off macOS,
// WinCtrl+Space on macOS.
const SUGGEST = "Control+Space";
const lastRun = () => page.evaluate(() => window.__mock.runs.at(-1));
async function setText(text) {
  await page.keyboard.press("Escape");
  await page.keyboard.press("Escape");
  await page.click(".monaco-editor .view-lines", { position: { x: 4, y: 4 } });
  await page.keyboard.press(`${MOD}+A`);
  await page.keyboard.press("Delete");
  await page.keyboard.insertText(text);
}
async function runKey() {
  await page.keyboard.press(`${MOD}+Enter`);
  await page.waitForFunction(() => !document.body.classList.contains("running"));
  await page.waitForTimeout(50);
}
const editorText = () =>
  page.$eval(".monaco-editor .view-lines", (e) => e.textContent.replace(/\u00a0/g, " "));
async function suggestions() {
  await page.waitForSelector(".suggest-widget.visible .monaco-list-row", { timeout: 3000 });
  return page.$$eval(".suggest-widget.visible .monaco-list-row", (rows) => rows.map((r) => r.getAttribute("aria-label") ?? r.textContent));
}

await page.goto(`http://localhost:${PORT}/`);
await page.waitForSelector(".monaco-editor .view-lines");
await page.waitForFunction(() => document.getElementById("status-left").textContent.includes("Connected"));

await test("loads saved page", async () => {
  const text = await page.$eval(".monaco-editor .view-lines", (e) => e.textContent);
  assert.match(text.replace(/ /g, " "), /select 42 as answer/);
});

await test("Cmd+Enter with no selection runs the statement at the cursor", async () => {
  await setText("select 1;\n\nselect 2\n  from t;\n\nselect 3");
  await page.keyboard.press(TOP);
  await runKey();
  assert.equal(await lastRun(), "select 1");
  // Inside a multi-line statement.
  await page.keyboard.press("ArrowDown"); await page.keyboard.press("ArrowDown"); await page.keyboard.press("ArrowDown");
  await runKey();
  assert.equal(await lastRun(), "select 2\n  from t");
  // On the blank line after it: snaps back to the previous statement.
  await page.keyboard.press("ArrowDown");
  await runKey();
  assert.equal(await lastRun(), "select 2\n  from t");
  // At the very end of the last statement.
  await page.keyboard.press(`${MOD}+End`);
  await runKey();
  assert.equal(await lastRun(), "select 3");
});

await test("Cmd+A then Cmd+Enter runs the whole page", async () => {
  await setText("select 1;\nselect 2;\nselect 3");
  await page.keyboard.press(`${MOD}+A`);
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
  await page.keyboard.press(`${MOD}+A`);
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

await test("extension functions are tiered: loaded, installed, not installed", async () => {
  await page.keyboard.press("Escape");
  await setText("select h3_c");
  let items = await suggestions();
  assert.ok(items.some((i) => i.includes("h3_cell_to_parent") && i.includes("installed")), items.join("|"));
  await page.keyboard.press("Escape");
  await setText("select st_ar");
  items = await suggestions();
  assert.ok(items.some((i) => i.includes("st_area") && i.includes("not installed")), items.join("|"));
  // Accepting a not-installed function adds INSTALL + LOAD above the statement
  // (core: INSTALL x; community: INSTALL x FROM community).
  await page.keyboard.press("Enter");
  await page.waitForFunction(() => /INSTALL spatial; LOAD spatial;/.test((document.querySelector(".monaco-editor .view-lines")?.textContent ?? "").replace(/\u00a0/g, " ")));
  let text = await page.$eval(".monaco-editor .view-lines", (e) => e.textContent.replace(/\u00a0/g, " "));
  assert.match(text, /st_area\(/);
  await page.keyboard.press("Escape");
  await setText("select pdf_te");
  await suggestions();
  await page.keyboard.press("Enter");
  await page.waitForFunction(() => /INSTALL pdf FROM community; LOAD pdf;/.test((document.querySelector(".monaco-editor .view-lines")?.textContent ?? "").replace(/\u00a0/g, " ")));
  text = await page.$eval(".monaco-editor .view-lines", (e) => e.textContent.replace(/\u00a0/g, " "));
  assert.match(text, /pdf_text\(/);
});

await test("`ext.` narrows to that extension and replaces the name", async () => {
  await page.keyboard.press("Escape");
  await setText("select h3.");
  await page.keyboard.press(SUGGEST);
  const items = await suggestions();
  assert.ok(items.every((i) => i.includes("h3_")), items.join("|"));
  assert.equal(items.length, 2, items.join("|"));
  await page.keyboard.press("Enter");
  await page.waitForFunction(() => /LOAD h3;/.test((document.querySelector(".monaco-editor .view-lines")?.textContent ?? "").replace(/\u00a0/g, " ")));
  const text = await page.$eval(".monaco-editor .view-lines", (e) => e.textContent.replace(/\u00a0/g, " "));
  assert.match(text, /select h3_(latlng_to_cell|cell_to_parent)\(/);
  assert.ok(!/select h3\./.test(text), text);
});

await test("⌃L browses extensions, then one extension's functions", async () => {
  await page.keyboard.press("Escape");
  await setText("select ");
  await page.evaluate(() => window.__quackpad.action("quackpad.pickExtension"));
  let items = await suggestions();
  assert.ok(items.some((i) => i.startsWith("h3")) && items.some((i) => i.startsWith("spatial")), items.join("|"));
  await page.keyboard.type("spat");
  await page.keyboard.press("Enter");
  await page.waitForTimeout(150);
  items = await suggestions();
  assert.ok(items.some((i) => i.includes("st_area")), items.join("|"));
  assert.ok(!items.some((i) => i.includes("h3_")), items.join("|"));
  await page.keyboard.press("Escape");
});

await test("⌃T browses tables", async () => {
  await page.keyboard.press("Escape");
  await setText("select ");
  await page.evaluate(() => window.__quackpad.action("quackpad.pickTable"));
  const items = await suggestions();
  assert.ok(items.some((i) => i.includes("events")) && items.some((i) => i.includes("customers")), items.join("|"));
  assert.ok(!items.some((i) => i.includes("regexp_replace")), items.join("|"));
  await page.keyboard.press("Escape");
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
  assert.equal(await page.textContent("#status-target"), "remote · PASSTHROUGH (Quack)");
  await page.click("#status-target");
  await page.waitForFunction(() => document.getElementById("status-target").textContent === "local · CATALOG");
  assert.equal(await page.evaluate(() => window.__mock.target), "local");
  await page.click(".monaco-editor .view-lines");
  await page.keyboard.press(`${MOD}+Shift+T`);
  await page.waitForFunction(() => document.getElementById("status-target").textContent === "remote · PASSTHROUGH (Quack)");
});

async function suggestAt(text, { wait = 800 } = {}) {
  await page.keyboard.press("Escape");
  await setText(text);
  await page.waitForTimeout(wait); // lets the stats prefetch finish
  await page.keyboard.press(`${MOD}+Space`);
  const items = await suggestions();
  return items.map((i) => i.split(",")[0].trim());
}

await test("WHERE ranks time and categorical columns first", async () => {
  const items = await suggestAt("select * from events where ");
  const pos = (n) => items.findIndex((i) => i.startsWith(n));
  assert.ok(pos("created_at") >= 0 && pos("event_type") >= 0, items.join("|"));
  assert.ok(pos("created_at") < pos("payload") && pos("event_type") < pos("payload"), items.slice(0, 8).join("|"));
  assert.ok(pos("event_type") < pos("event_id"), items.slice(0, 8).join("|"));
});

await test("GROUP BY ranks low-cardinality columns first", async () => {
  const items = await suggestAt("select count(*) from events group by ");
  assert.ok(items[0].startsWith("event_type"), items.slice(0, 6).join("|"));
});

await test("JOIN suggests related tables with the ON clause", async () => {
  const items = await suggestAt("select * from events e join cus");
  assert.ok(items[0].startsWith("customers c on c.id = e.customer_id"), items.slice(0, 6).join("|"));
  await page.keyboard.press("Enter");
  await page.waitForTimeout(200);
  const line = await page.$eval(".monaco-editor .view-lines", (e) => e.textContent.replace(/\u00a0/g, " "));
  assert.match(line, /join customers c on c\.id = e\.customer_id/);
});

await test("ON suggests whole join conditions", async () => {
  const items = await suggestAt("select * from events e join customers c on ");
  assert.equal(items[0], "c.id = e.customer_id", items.slice(0, 4).join("|"));
});

await test("SELECT offers COLUMNS(*) and star expressions", async () => {
  const items = await suggestAt("select col", { wait: 0 });
  assert.ok(items[0].startsWith("columns(*)"), items.slice(0, 5).join("|"));
  await page.keyboard.press("Enter");
  const line = await page.$eval(".monaco-editor .view-lines", (e) => e.textContent.replace(/\u00a0/g, " "));
  assert.match(line, /select columns\(\*\)/);
  const upper = await suggestAt("SELECT ", { wait: 0 });
  assert.ok(upper.some((i) => i.startsWith("COLUMNS(*)")), upper.slice(0, 5).join("|"));
  assert.ok(upper.some((i) => i.startsWith("* EXCLUDE")), upper.slice(0, 9).join("|"));
});

await test("column usage history changes the ranking", async () => {
  const before = await suggestAt("select * from events where ");
  const rank = (items) => items.findIndex((i) => i.startsWith("payload"));
  for (let i = 0; i < 4; i++) {
    await setText("select * from events where payload = 'x'");
    await runKey();
  }
  const after = await suggestAt("select * from events where ");
  assert.ok(rank(after) < rank(before), `${rank(before)} -> ${rank(after)}`);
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

await test("opening a folder fills the sidebar and a file opens in its own tab", async () => {
  await page.evaluate(() => window.__quackpad.openFolder("/tmp/reviews"));
  await page.waitForSelector("#file-list .file");
  const files = await page.$$eval("#file-list .file", (els) => els.map((e) => e.textContent));
  assert.deepEqual(files, ["hostfs-read.sql", "hostfs-csv.sql", "sub/bundle.sql"]);
  await page.click('#file-list .file:has-text("hostfs-csv.sql")');
  await page.waitForSelector('#tabs .tab.active:has-text("hostfs-csv.sql")');
  // Scratch is always there, and is never a file.
  const tabs = await page.$$eval("#tabs .tab", (els) => els.map((e) => e.textContent.replace(/\u00d7$/, "")));
  assert.deepEqual(tabs, ["Scratch", "hostfs-csv.sql"]);
  assert.match(await editorText(), /hostfs-csv\.sql/);
});

await test("editing a file marks the tab dirty and Cmd+S writes it", async () => {
  await page.click(".monaco-editor .view-lines", { position: { x: 4, y: 4 } });
  await page.keyboard.insertText("-- delete this, this sucks\n");
  await page.waitForSelector("#tabs .tab.active.dirty");
  await page.keyboard.press(`${MOD}+S`);
  await page.waitForFunction(() => window.__mock.writes.length > 0);
  const [path] = await page.evaluate(() => window.__mock.writes);
  assert.equal(path, "/tmp/reviews/hostfs-csv.sql");
  const text = await page.evaluate((p) => window.__mock.files[p], "/tmp/reviews/hostfs-csv.sql");
  assert.match(text, /delete this, this sucks/);
  assert.equal(await page.$("#tabs .tab.active.dirty"), null, "tab still dirty after saving");
});

await test("a run from a file is recorded against that file", async () => {
  await setText("select 7 as seven;");
  await runKey();
  await page.waitForFunction(() => window.__mock.runs.length > 0);
  const where = await page.evaluate(() => window.__mock.lastWhere);
  assert.equal(where.path, "/tmp/reviews/hostfs-csv.sql");
  assert.equal(typeof where.lineFrom, "number");
});

await test("switching tabs keeps each file's own text", async () => {
  await page.evaluate(() => window.__quackpad.openFile("/tmp/reviews/sub/bundle.sql"));
  await page.waitForSelector('#tabs .tab.active:has-text("bundle.sql")');
  assert.match(await editorText(), /bundle\.sql/);
  await page.click('#tabs .tab:has-text("hostfs-csv.sql")');
  await page.waitForSelector('#tabs .tab.active:has-text("hostfs-csv.sql")');
  assert.match(await editorText(), /select 7 as seven/);
});

await test("closing a saved tab leaves the others and never touches the file", async () => {
  const before = await page.evaluate(() => window.__mock.writes.length);
  await page.click('#tabs .tab:has-text("bundle.sql") .close');
  await page.waitForFunction(() =>
    ![...document.querySelectorAll("#tabs .tab")].some((t) => t.textContent.includes("bundle.sql")));
  assert.equal(await page.evaluate(() => window.__mock.writes.length), before);
  assert.equal(await page.evaluate(() => window.__mock.tabs.length), 1);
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
