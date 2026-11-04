import type { ResultSet } from "./backend";

const FONT_PX = 12;
const HEADER_H = 28;
const GUTTER_MIN = 88;
const OVERSCAN = 8;
const DETAIL_MAX_H = 320;
const CELL_CHARS = 500;
const FONT_KEY = "quackpad.gridFontSize";
const VIEW_KEY = "quackpad.gridView";
const COLUMNS_KEY = "quackpad.gridCollapsedColumns";
const COLLAPSED_W = 260;
// While a long-text column is open, the columns around it stop here and give it the room.
const BESIDE_TEXT_MAX_W = 280;
const NATURAL_MAX_W = 420;
const READING_MIN_W = 280;
// A value at least this long is text to read, so its column shares the free width.
const LONG_TEXT_CHARS = 120;
// Past this width long lines stop being comfortable to read.
const READING_MAX_W = 960;
// Drawn beyond the viewport in the full view: one wrapped row can be taller than the window.
const WRAP_OVERSCAN_PX = 600;
// A nested value this short stays on one line as its JSON.
const INLINE_NESTED_CHARS = 80;

interface Cell {
  r: number;
  c: number;
}

/** Virtualised, read-only result grid with range selection and copy. */
export class ResultGrid {
  private root: HTMLElement;
  private scroller: HTMLDivElement;
  private sizer: HTMLDivElement;
  private header: HTMLDivElement;
  private body: HTMLDivElement;
  private message: HTMLDivElement;
  private expanded = new Map<string, { cell: Cell; text: string; lineCount: number }>();
  private fullContent = readStorage(VIEW_KEY) !== "compact";
  /** Full view only: each row's height and the y of each row, with one extra entry for the total. */
  private heights: Float64Array | null = null;
  private tops: Float64Array | null = null;
  private wide = new Set<number>();
  private resized = new Set<number>();
  private fitWidth = 0;
  private fitHeight = 0;
  /** Each column the person has opened or closed, by name, so the choice survives the next run. */
  private collapsedChoice = readCollapsedChoice();
  private charPx = 7.2;
  private lastWindow = "";
  private pendingRender = false;
  /** Per row: the text of each long nested value in the full view, parsed once. */
  private display = new WeakMap<object, Map<number, string>>();
  private data: ResultSet | null = null;
  private originalRows: ResultSet["rows"] = [];
  private sort: { column: number; descending: boolean } | null = null;
  private widths: number[] = [];
  private offsets: number[] = [];
  private columnSignature = "";
  private gutter = GUTTER_MIN;
  private anchor: Cell | null = null;
  private focus: Cell | null = null;
  private frame = 0;
  private fontPx = FONT_PX;
  private rowH = FONT_PX * 2;
  /** Per row: the cell texts a nested value shows, computed once, not per frame. */
  private nested = new WeakMap<object, (string | null)[]>();

  constructor(root: HTMLElement) {
    this.root = root;
    root.classList.add("grid-root");
    const saved = Number(readStorage(FONT_KEY));
    this.applyFont(saved >= 8 && saved <= 40 ? saved : FONT_PX);
    root.innerHTML = "";
    this.message = el("div", "grid-message");
    this.scroller = el("div", "grid-scroller");
    this.scroller.tabIndex = 0;
    this.sizer = el("div", "grid-sizer");
    this.header = el("div", "grid-header");
    this.body = el("div", "grid-body");
    this.sizer.append(this.body);
    this.scroller.append(this.header, this.sizer);
    root.append(this.message, this.scroller);

    this.scroller.addEventListener("scroll", () => this.schedule(true));
    new ResizeObserver(() => {
      if (this.data) {
        if (this.fullContent && (this.scroller.clientWidth !== this.fitWidth || this.scroller.clientHeight !== this.fitHeight)) {
          this.fit();
          this.renderHeader();
        } else {
          this.layout();
        }
      }
      this.schedule();
    }).observe(this.scroller);
    this.scroller.addEventListener("mousedown", (e) => this.onMouseDown(e));
    this.scroller.addEventListener("dblclick", (e) => this.onDoubleClick(e));
    this.scroller.addEventListener("keydown", (e) => this.onKey(e));
    this.showMessage("Cmd+Enter runs the selection, or the whole page when nothing is selected.");
  }

  showMessage(text: string, kind: "info" | "error" | "ok" = "info") {
    this.data = null;
    this.closeViewer();
    this.scroller.hidden = true;
    this.message.hidden = false;
    this.message.className = `grid-message ${kind}`;
    this.message.textContent = text;
  }

  setResult(rs: ResultSet) {
    const preserveHorizontal = this.columnSignature === this.signature(rs);
    const scrollLeft = preserveHorizontal ? this.scroller.scrollLeft : 0;
    this.expanded.clear();
    this.data = rs;
    this.columnSignature = this.signature(rs);
    this.originalRows = rs.rows.slice();
    this.sort = null;
    this.resized.clear();
    this.anchor = this.focus = null;
    if (!rs.columns.length) {
      this.showMessage("OK", "ok");
      return;
    }
    this.message.hidden = true;
    this.scroller.hidden = false;
    // A short, one-row nested answer is usually the answer itself. Show it
    // immediately in the grid rather than making the person open a preview.
    if (!this.fullContent && rs.rows.length === 1) {
      const c = rs.rows[0].findIndex((value, index) => value !== null && value.length <= 16_000 && nestedPreview(value, rs.columns[index].type) !== null);
      if (c >= 0) this.expand({ r: 0, c }, formatValue(rs.rows[0][c]));
    }
    this.measure();
    this.scroller.scrollTop = 0;
    this.scroller.scrollLeft = scrollLeft;
    this.renderHeader();
    this.render();
  }

  hasResult(): boolean {
    return !!this.data;
  }

  selectedCells() {
    return this.data ? this.selection() : null;
  }

  focusGrid() {
    if (this.data) this.scroller.focus();
  }

  /** Text size of the results, in px; rows scale with it. Cmd +/- and Cmd 0 while the results have focus. */
  zoom(delta: number) {
    this.applyFont(delta === 0 ? FONT_PX : this.fontPx + delta);
    writeStorage(FONT_KEY, String(this.fontPx));
    if (this.data) {
      this.measure();
      this.renderHeader();
      this.render();
    }
  }

  private applyFont(px: number) {
    this.fontPx = Math.max(8, Math.min(40, px));
    this.rowH = Math.round(this.fontPx * 2);
    this.root.style.setProperty("--grid-font", `${this.fontPx}px`);
    this.root.style.setProperty("--grid-row", `${this.rowH}px`);
  }

  /** What a nested (STRUCT, LIST, MAP, JSON) value shows in its cell: its size, then its text. */
  private nestedText(r: number, c: number): string | null {
    const rs = this.data!;
    const row = rs.rows[r] as unknown as object;
    let cached = this.nested.get(row);
    if (!cached) {
      cached = rs.columns.map((col, i) => nestedPreview(rs.rows[r][i], col.type));
      this.nested.set(row, cached);
    }
    return cached[c];
  }

  private measure() {
    const rs = this.data!;
    const ctx = document.createElement("canvas").getContext("2d")!;
    const style = getComputedStyle(this.root);
    ctx.font = `${this.fontPx}px ${style.getPropertyValue("--mono").trim() || "monospace"}`;
    this.charPx = ctx.measureText("0").width;
    this.wide.clear();
    const sample = rs.rows.slice(0, 300);
    this.widths = rs.columns.map((col, c) => {
      // Header shows the name plus a smaller type label.
      let w = ctx.measureText(col.name).width + ctx.measureText(col.type).width * 0.85 + 30;
      for (const row of sample) {
        const v = row[c];
        const t = v === null ? "NULL" : v.length > 80 ? v.slice(0, 80) : v;
        w = Math.max(w, ctx.measureText(t).width + 20);
        if (v !== null && (v.length >= LONG_TEXT_CHARS || v.includes("\n"))) this.wide.add(c);
      }
      return Math.round(Math.min(Math.max(w, 56), NATURAL_MAX_W));
    });
    this.gutter = Math.max(GUTTER_MIN, Math.round(ctx.measureText(String(rs.rows.length)).width + 20));
    this.fit();
  }

  /** Full view: long-text columns share the free width, then each row takes the height of its tallest cell. */
  private fit() {
    const rs = this.data!;
    if (!this.fullContent) {
      this.heights = this.tops = null;
      this.layout();
      return;
    }
    this.fitWidth = this.scroller.clientWidth;
    this.fitHeight = this.scroller.clientHeight;
    const cap = this.rowCap();
    for (const c of this.wide) if (this.isCollapsed(c)) this.widths[c] = COLLAPSED_W;
    const sharing = [...this.wide].filter((c) => !this.resized.has(c) && !this.isCollapsed(c));
    if (sharing.length) {
      this.widths.forEach((w, c) => {
        if (!this.wide.has(c) && !this.resized.has(c)) this.widths[c] = Math.min(w, BESIDE_TEXT_MAX_W);
      });
      const taken = this.widths.reduce((sum, w, c) => sum + (sharing.includes(c) ? 0 : w), 0);
      const share = Math.floor((this.fitWidth - this.gutter - taken) / sharing.length);
      for (const c of sharing) this.widths[c] = Math.min(Math.max(share, READING_MIN_W), READING_MAX_W);
    }
    // 17 is the cell's horizontal padding and border.
    const columns = this.widths.map((w) => Math.max(1, Math.floor((w - 17) / this.charPx)));
    const heights = new Float64Array(rs.rows.length);
    const tops = new Float64Array(rs.rows.length + 1);
    for (let r = 0; r < rs.rows.length; r++) {
      let lines = 1;
      for (let c = 0; c < columns.length; c++) {
        const v = rs.rows[r][c];
        if (this.isCollapsed(c)) continue;
        if (v !== null && (v.length > columns[c] || v.includes("\n"))) lines = Math.max(lines, wrappedLines(this.displayText(r, c), columns[c]));
      }
      heights[r] = lines === 1 ? this.rowH : Math.min(cap, Math.ceil(lines * this.fontPx * 1.5 + this.fontPx * 0.5) + 1);
      tops[r + 1] = tops[r] + heights[r];
    }
    this.heights = heights;
    this.tops = tops;
    this.layout();
  }

  /** With several long-text columns only the first starts open, so one column reads at full width and the rest stay one line. */
  private isCollapsed(c: number) {
    if (!this.fullContent || !this.wide.has(c)) return false;
    return this.collapsedChoice[this.data!.columns[c].name] ?? c !== Math.min(...this.wide);
  }

  private toggleColumn(c: number) {
    this.collapsedChoice[this.data!.columns[c].name] = !this.isCollapsed(c);
    writeStorage(COLUMNS_KEY, JSON.stringify(this.collapsedChoice));
    this.resized.delete(c);
    this.measure();
    this.renderHeader();
    this.render();
  }

  /** A row never outgrows the results pane: a longer value scrolls inside its own cell, so the next row is always one scroll away. */
  private rowCap() {
    return Math.max(this.rowH * 6, this.scroller.clientHeight - HEADER_H);
  }

  /** The whole value as read in the full view: an array's strings one after another, other nested values as indented JSON. */
  private displayText(r: number, c: number): string {
    const rs = this.data!;
    const value = rs.rows[r][c];
    if (value === null) return "NULL";
    if (value.length <= INLINE_NESTED_CHARS || !isNestedType(rs.columns[c].type)) return value;
    const row = rs.rows[r] as unknown as object;
    let cached = this.display.get(row);
    if (!cached) this.display.set(row, cached = new Map());
    let text = cached.get(c);
    if (text === undefined) {
      text = readableNested(value);
      cached.set(c, text);
    }
    return text;
  }

  private rowHeight(r: number) {
    return this.heights ? this.heights[r] : this.rowH;
  }

  private layout() {
    let x = this.gutter;
    this.offsets = this.widths.map((w) => {
      const at = x;
      x += w;
      return at;
    });
    this.sizer.style.width = `${x}px`;
    const detailRows = new Set([...this.expanded.values()].map(({ cell }) => cell.r));
    const extra = [...detailRows].reduce((height, row) => height + this.detailHeight(row), 0);
    const rows = this.tops ? this.tops[this.data!.rows.length] : this.data!.rows.length * this.rowH;
    this.sizer.style.height = `${rows + extra}px`;
    this.header.style.width = `${x}px`;
  }

  /** Grows a drawn row the line estimate left too short, such as one holding wide characters. */
  private growClippedRows() {
    if (!this.heights || !this.tops) return;
    const cap = this.rowCap();
    let grew = false;
    for (const cell of this.body.querySelectorAll<HTMLElement>(".grid-cell.wrap")) {
      const r = Number(cell.dataset.r);
      if (cell.scrollHeight <= cell.clientHeight || this.heights[r] >= cap) continue;
      this.heights[r] = Math.min(cap, cell.scrollHeight + 1);
      grew = true;
    }
    if (!grew) return;
    for (let r = 0; r < this.heights.length; r++) this.tops[r + 1] = this.tops[r] + this.heights[r];
    this.layout();
    this.schedule();
  }

  private detailWidth() {
    const preferred = this.expanded.size > 1 ? 800 : 480;
    return Math.max(120, Math.min(preferred, this.scroller.clientWidth - this.gutter - 24));
  }

  private signature(rs: ResultSet) {
    return JSON.stringify(rs.columns.map(({ name, type }) => [name, type]));
  }

  private cellKey(cell: Cell) { return `${cell.r}:${cell.c}`; }

  private expand(cell: Cell, text: string) {
    this.expanded.set(this.cellKey(cell), { cell, text, lineCount: text.split(/\r\n|\r|\n/).length });
  }

  private detailHeight(row: number) {
    const cells = [...this.expanded.values()].filter(({ cell }) => cell.r === row);
    if (!cells.length) return 0;
    const contentHeight = Math.max(...cells.map(({ lineCount }) => 70 + Math.min(lineCount, 8) * Math.ceil(this.fontPx * 1.5)));
    return Math.min(contentHeight, DETAIL_MAX_H, Math.max(64, (this.scroller.clientHeight - HEADER_H) / 2));
  }

  private rowTop(r: number) {
    let extra = 0;
    const detailRows = new Set([...this.expanded.values()].map(({ cell }) => cell.r).filter((row) => row < r));
    for (const row of detailRows) extra += this.detailHeight(row);
    return (this.tops ? this.tops[r] : r * this.rowH) + extra;
  }

  private rowAt(y: number) {
    let low = 0;
    let high = this.data!.rows.length;
    while (low < high) {
      const mid = Math.floor((low + high) / 2);
      if (this.rowTop(mid) <= y) low = mid + 1;
      else high = mid;
    }
    const row = Math.max(0, low - 1);
    return y < this.rowTop(row) + this.rowHeight(row) + this.detailHeight(row) ? row : Math.min(row + 1, this.data!.rows.length - 1);
  }

  private renderHeader() {
    const rs = this.data!;
    this.header.innerHTML = "";
    const corner = el("div", "grid-cell grid-corner");
    corner.style.width = `${this.gutter}px`;
    const toggle = el("button", "grid-content-toggle");
    toggle.textContent = this.fullContent ? "Compact" : "Full values";
    toggle.title = this.fullContent ? "Show one line per row" : "Wrap every value and show it whole";
    toggle.setAttribute("aria-pressed", String(this.fullContent));
    toggle.addEventListener("click", () => {
      this.fullContent = !this.fullContent;
      writeStorage(VIEW_KEY, this.fullContent ? "full" : "compact");
      this.expanded.clear();
      this.measure();
      this.renderHeader();
      this.render();
    });
    corner.append(toggle);
    this.header.append(corner);
    rs.columns.forEach((col, c) => {
      const h = el("div", "grid-cell grid-head");
      h.setAttribute("role", "columnheader");
      h.setAttribute("aria-sort", this.sort?.column === c ? (this.sort.descending ? "descending" : "ascending") : "none");
      h.style.left = `${this.offsets[c]}px`;
      h.style.width = `${this.widths[c]}px`;
      h.title = `${col.name} ${col.type}`;
      const name = el("span", "grid-head-name");
      name.textContent = col.name + (this.sort?.column === c ? (this.sort.descending ? " ↓" : " ↑") : "");
      const type = el("span", "grid-head-type");
      type.textContent = col.type;
      const handle = el("span", "grid-resize");
      handle.addEventListener("mousedown", (e) => this.startResize(e, c));
      handle.addEventListener("click", (e) => e.stopPropagation());
      h.addEventListener("click", () => this.sortColumn(c));
      if (this.fullContent && this.wide.has(c)) {
        const collapsed = this.isCollapsed(c);
        const fold = el("button", "grid-col-toggle");
        fold.textContent = collapsed ? "▸" : "▾";
        fold.title = collapsed ? `Expand ${col.name}` : `Collapse ${col.name}`;
        fold.setAttribute("aria-expanded", String(!collapsed));
        fold.addEventListener("click", (e) => {
          e.stopPropagation();
          this.toggleColumn(c);
        });
        h.append(fold);
      }
      h.append(name, type, handle);
      h.dataset.c = String(c);
      this.header.append(h);
    });
  }

  /** A scroll redraws only when it changes which rows or columns are drawn, so long text is not laid out again every frame. */
  private schedule(scrolled = false) {
    if (!scrolled) this.pendingRender = true;
    if (this.frame) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = 0;
      const onlyIfMoved = !this.pendingRender;
      this.pendingRender = false;
      this.render(onlyIfMoved);
    });
  }

  private render(onlyIfMoved = false) {
    const rs = this.data;
    if (!rs || this.scroller.hidden) return;
    const scrollPositions = new Map([...this.body.querySelectorAll<HTMLElement>("[data-scroll-key]")]
      .map((node) => [node.dataset.scrollKey!, [node.scrollLeft, node.scrollTop] as const]));
    const top = this.scroller.scrollTop;
    const height = this.scroller.clientHeight - HEADER_H;
    const left = this.scroller.scrollLeft;
    const width = this.scroller.clientWidth;
    const r0 = this.fullContent ? this.rowAt(Math.max(0, top - WRAP_OVERSCAN_PX)) : Math.max(0, this.rowAt(top) - OVERSCAN);
    const r1 = this.fullContent
      ? Math.min(rs.rows.length, this.rowAt(top + height + WRAP_OVERSCAN_PX) + 1)
      : Math.min(rs.rows.length, this.rowAt(top + height) + OVERSCAN + 1);
    let c0 = 0;
    while (c0 < this.widths.length - 1 && this.offsets[c0] + this.widths[c0] < left + this.gutter) c0++;
    let c1 = c0;
    while (c1 < this.widths.length && this.offsets[c1] < left + width) c1++;
    const drawn = `${r0},${r1},${c0},${c1},${left}`;
    if (onlyIfMoved && drawn === this.lastWindow) return;
    this.lastWindow = drawn;

    const sel = this.selection();
    const frag = document.createDocumentFragment();
    for (let r = r0; r < r1; r++) {
      const row = rs.rows[r];
      const y = this.rowTop(r);
      const rowHeight = this.rowHeight(r);
      const g = el("div", "grid-cell grid-gutter");
      g.style.top = `${y}px`;
      g.style.left = `${left}px`;
      g.style.width = `${this.gutter}px`;
      g.style.height = `${rowHeight}px`;
      if (this.fullContent) g.append(pinned(String(r + 1)));
      else g.textContent = String(r + 1);
      for (let c = c0; c < c1; c++) {
        const v = row[c];
        const cell = el("div", "grid-cell");
        cell.style.top = `${y}px`;
        cell.style.left = `${this.offsets[c]}px`;
        cell.style.width = `${this.widths[c]}px`;
        cell.style.height = `${rowHeight}px`;
        if (v === null) {
          cell.classList.add("null");
          cell.textContent = "NULL";
        } else if (this.isCollapsed(c)) {
          cell.classList.add("collapsed");
          cell.title = `Expand ${rs.columns[c].name}`;
          cell.textContent = "▸ " + (this.nestedText(r, c) ?? v.slice(0, CELL_CHARS));
        } else if (this.fullContent) {
          cell.classList.add("wrap");
          // Short values stay in view while a tall row scrolls, so the reader always knows which row this is.
          if (this.wide.has(c)) {
            cell.textContent = this.displayText(r, c);
            cell.dataset.scrollKey = `cell:${r}:${c}`;
          } else {
            cell.append(pinned(v));
          }
          if (rs.columns[c].numeric) cell.classList.add("num");
        } else {
          const preview = this.nestedText(r, c);
          const isOpen = this.expanded.has(this.cellKey({ r, c }));
          // A nested value is shown, not hidden behind "open": its size, then
          // as much of its text as fits. One click unfurls the whole value.
          cell.textContent = preview ? (isOpen ? "▾ " : "▸ ") + preview : (v.length > CELL_CHARS ? v.slice(0, CELL_CHARS) + "…" : v);
          if (preview) {
            cell.classList.add("nested");
            cell.title = "Click to unfurl the whole value";
          }
          if (rs.columns[c].numeric) cell.classList.add("num");
        }
        if (sel && r >= sel.r0 && r <= sel.r1 && c >= sel.c0 && c <= sel.c1) cell.classList.add("selected");
        if (this.focus && this.focus.r === r && this.focus.c === c) cell.classList.add("focused");
        cell.dataset.r = String(r);
        cell.dataset.c = String(c);
        frag.append(cell);
      }
      frag.append(g);
    }
    const expandedRows = new Set([...this.expanded.values()].map(({ cell }) => cell.r).filter((r) => r >= r0 && r < r1));
    for (const row of expandedRows) {
      const cells = [...this.expanded.values()].filter(({ cell }) => cell.r === row);
      const detail = el("div", "grid-inline-detail");
      detail.style.top = `${this.rowTop(row) + this.rowH}px`;
      detail.style.left = `${left + this.gutter + 8}px`;
      detail.style.width = `${this.detailWidth()}px`;
      detail.style.height = `${this.detailHeight(row)}px`;
      detail.dataset.scrollKey = `tray:${row}`;
      detail.setAttribute("aria-label", `Expanded values for row ${row + 1}`);
      for (const { cell, text } of cells) {
        const card = el("section", "grid-viewer-card");
        const head = el("div", "grid-viewer-head");
        const title = el("span", "");
        title.textContent = `${rs.columns[cell.c].name} · row ${cell.r + 1}`;
        const copy = el("button", "grid-viewer-copy");
        copy.textContent = "Copy";
        copy.addEventListener("click", () => void navigator.clipboard.writeText(text));
        const close = el("button", "grid-viewer-copy");
        close.textContent = "Close";
        close.setAttribute("aria-label", `Close ${rs.columns[cell.c].name} value`);
        close.addEventListener("click", () => this.closeViewer(cell));
        head.append(title, copy, close);
        const pre = el("pre", "grid-viewer-body");
        pre.dataset.scrollKey = `viewer:${cell.r}:${cell.c}`;
        pre.textContent = text;
        card.append(head, pre);
        detail.append(card);
      }
      frag.append(detail);
    }
    this.body.replaceChildren(frag);
    for (const node of this.body.querySelectorAll<HTMLElement>("[data-scroll-key]")) {
      const position = scrollPositions.get(node.dataset.scrollKey!);
      if (position) [node.scrollLeft, node.scrollTop] = position;
    }
    this.growClippedRows();
  }

  private selection() {
    if (!this.anchor || !this.focus) return null;
    return {
      r0: Math.min(this.anchor.r, this.focus.r),
      r1: Math.max(this.anchor.r, this.focus.r),
      c0: Math.min(this.anchor.c, this.focus.c),
      c1: Math.max(this.anchor.c, this.focus.c),
    };
  }

  private cellAt(e: MouseEvent): Cell | null {
    const t = (e.target as HTMLElement).closest<HTMLElement>(".grid-cell");
    if (!t) return null;
    if (t.classList.contains("grid-head")) return { r: -1, c: Number(t.dataset.c) };
    if (t.dataset.r === undefined) return null;
    return { r: Number(t.dataset.r), c: Number(t.dataset.c) };
  }

  private onMouseDown(e: MouseEvent) {
    const target = e.target as HTMLElement;
    if (target.classList.contains("grid-resize")) return;
    if (target.classList.contains("wrap")) {
      // A press on the cell scrollbar has to reach the browser, or the scrollbar cannot be dragged.
      const scrollbar = target.offsetWidth - target.clientWidth;
      if (scrollbar > 0 && e.clientX >= target.getBoundingClientRect().right - scrollbar) return;
    }
    const cell = this.cellAt(e);
    if (!cell || !this.data) return;
    // Selecting a cell redraws the virtualized row, so the browser cannot
    // deliver a normal dblclick to the original DOM node. Use click count.
    if (cell.r >= 0 && e.detail >= 2) {
      e.preventDefault();
      this.openViewer(cell);
      return;
    }
    // Cells are re-rendered below, so focus the scroller explicitly rather
    // than relying on the (soon detached) click target.
    e.preventDefault();
    this.scroller.focus({ preventScroll: true });
    if (cell.r === -1) return;
    if (e.shiftKey && this.anchor) this.focus = cell;
    else this.anchor = this.focus = cell;
    // One click on a nested value unfurls it (and folds it again).
    if (!e.shiftKey && this.isCollapsed(cell.c)) {
      this.toggleColumn(cell.c);
      return;
    }
    if (!this.fullContent && !e.shiftKey && this.nestedText(cell.r, cell.c) !== null) {
      this.openViewer(cell);
      return;
    }
    this.render();
    const move = (ev: MouseEvent) => {
      const c = this.cellAt(ev);
      if (c && c.r >= 0) {
        this.focus = c;
        this.schedule();
      }
    };
    const up = () => {
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
    };
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
  }

  private onDoubleClick(e: MouseEvent) {
    const cell = this.cellAt(e);
    if (!cell || cell.r < 0 || !this.data) return;
    this.openViewer(cell);
  }

  private sortColumn(c: number) {
    if (!this.data) return;
    const scrollLeft = this.scroller.scrollLeft;
    const descending = this.sort?.column === c && !this.sort.descending;
    this.sort = { column: c, descending };
    this.closeViewer();
    this.anchor = this.focus = null;
    const numeric = this.data.columns[c].numeric;
    const collator = new Intl.Collator(undefined, { numeric: true, sensitivity: "base" });
    this.data.rows = this.originalRows
      .map((row, index) => ({ row, index }))
      .sort((a, b) => {
        const av = a.row[c], bv = b.row[c];
        if (av === null || bv === null) return av === bv ? a.index - b.index : av === null ? 1 : -1;
        const an = numeric ? Number(av) : NaN;
        const bn = numeric ? Number(bv) : NaN;
        const order = Number.isFinite(an) && Number.isFinite(bn) ? Math.sign(an - bn) : collator.compare(av, bv);
        return (descending ? -order : order) || a.index - b.index;
      })
      .map(({ row }) => row);
    this.scroller.scrollTop = 0;
    this.scroller.scrollLeft = scrollLeft;
    this.fit();
    this.renderHeader();
    this.render();
  }

  private openViewer(cell: Cell) {
    // The full view shows the whole value once its column is open.
    if (this.fullContent) {
      if (this.isCollapsed(cell.c)) this.toggleColumn(cell.c);
      return;
    }
    if (this.expanded.has(this.cellKey(cell))) {
      this.closeViewer(cell);
      return;
    }
    const rs = this.data!;
    const v = rs.rows[cell.r][cell.c];
    const text = formatValue(v);
    this.expand(cell, text);
    this.layout();
    this.render();
    this.scroller.focus({ preventScroll: true });
  }

  private closeViewer(cell?: Cell) {
    if (!this.expanded.size) return;
    if (cell) this.expanded.delete(this.cellKey(cell));
    else this.expanded.clear();
    if (this.data) this.layout();
    this.render();
  }

  private onKey(e: KeyboardEvent) {
    const rs = this.data;
    if (!rs) return;
    if (e.key === "Escape" && this.expanded.size) {
      e.preventDefault();
      this.closeViewer();
      return;
    }
    const mod = e.metaKey || e.ctrlKey;
    if (mod && e.key.toLowerCase() === "c") {
      e.preventDefault();
      this.copy();
      return;
    }
    if (mod && e.key.toLowerCase() === "a") {
      e.preventDefault();
      this.anchor = { r: 0, c: 0 };
      this.focus = { r: rs.rows.length - 1, c: rs.columns.length - 1 };
      this.render();
      return;
    }
    if (e.key === "Enter" && this.focus) {
      e.preventDefault();
      this.openViewer(this.focus);
      return;
    }
    const moves: Record<string, [number, number]> = {
      ArrowUp: [-1, 0], ArrowDown: [1, 0], ArrowLeft: [0, -1], ArrowRight: [0, 1],
    };
    const d = moves[e.key];
    if (!d) return;
    e.preventDefault();
    const from = this.focus ?? { r: 0, c: 0 };
    const next = {
      r: clamp(from.r + d[0], 0, rs.rows.length - 1),
      c: clamp(from.c + d[1], 0, rs.columns.length - 1),
    };
    if (!e.shiftKey || !this.anchor) this.anchor = next;
    this.focus = next;
    this.scrollIntoView(next);
    this.render();
  }

  private scrollIntoView(cell: Cell) {
    const s = this.scroller;
    const y = this.rowTop(cell.r);
    const viewH = s.clientHeight - HEADER_H;
    const rowHeight = this.rowHeight(cell.r);
    if (y < s.scrollTop || rowHeight > viewH) s.scrollTop = y;
    else if (y + rowHeight > s.scrollTop + viewH) s.scrollTop = y + rowHeight - viewH;
    const x = this.offsets[cell.c];
    const w = this.widths[cell.c];
    if (x - this.gutter < s.scrollLeft) s.scrollLeft = x - this.gutter;
    else if (x + w > s.scrollLeft + s.clientWidth) s.scrollLeft = x + w - s.clientWidth;
  }

  /** Copies the selection as TSV, with a header row when more than one row is selected. */
  private copy() {
    const rs = this.data!;
    const sel = this.selection();
    if (!sel) return;
    const lines: string[] = [];
    if (sel.r1 > sel.r0) lines.push(rs.columns.slice(sel.c0, sel.c1 + 1).map((c) => c.name).join("\t"));
    for (let r = sel.r0; r <= sel.r1; r++) {
      lines.push(rs.rows[r].slice(sel.c0, sel.c1 + 1).map((v) => (v === null ? "" : v.replace(/[\t\n]/g, " "))).join("\t"));
    }
    void navigator.clipboard.writeText(lines.join("\n"));
  }

  private startResize(e: MouseEvent, c: number) {
    e.preventDefault();
    e.stopPropagation();
    const startX = e.clientX;
    const startW = this.widths[c];
    const move = (ev: MouseEvent) => {
      this.widths[c] = Math.max(40, startW + ev.clientX - startX);
      this.resized.add(c);
      this.layout();
      this.renderHeader();
      this.schedule();
    };
    const up = () => {
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
      if (this.fullContent && this.resized.has(c)) {
        this.fit();
        this.renderHeader();
        this.schedule();
      }
    };
    window.addEventListener("mousemove", move);
    window.addEventListener("mouseup", up);
  }
}

function el<K extends keyof HTMLElementTagNameMap>(tag: K, cls: string): HTMLElementTagNameMap[K] {
  const e = document.createElement(tag);
  e.className = cls;
  return e;
}

const clamp = (v: number, lo: number, hi: number) => Math.min(Math.max(v, lo), hi);

function pinned(text: string) {
  const span = el("span", "grid-pinned");
  span.textContent = text;
  return span;
}

function isNestedType(type: string) {
  return type.includes("STRUCT") || type.includes("MAP") || type.endsWith("[]") || type === "JSON";
}

function readableNested(value: string): string {
  try {
    const parsed: unknown = JSON.parse(value);
    if (Array.isArray(parsed) && parsed.every((item) => typeof item === "string")) return parsed.join("\n\n");
    return JSON.stringify(parsed, null, 2);
  } catch {
    return value;
  }
}

/** Lines a monospaced value takes at this many characters per line, breaking at spaces as the browser does. */
function wrappedLines(text: string, columns: number): number {
  let lines = 0;
  for (const paragraph of text.split(/\r\n|\r|\n/)) {
    lines++;
    if (paragraph.length <= columns) continue;
    let at = 0;
    for (const word of paragraph.split(" ")) {
      if (at > 0 && at + 1 + word.length > columns) {
        lines++;
        at = 0;
      } else if (at > 0) {
        at++;
      }
      at += word.length;
      while (at > columns) {
        lines++;
        at -= columns;
      }
    }
  }
  return lines;
}

/** "4 items · [{"id": …" for a nested value, null for anything else. Parses once per row, so the size is known without a click. */
function nestedPreview(value: string | null, type: string): string | null {
  if (value === null || !isNestedType(type)) return null;
  try {
    const parsed: unknown = JSON.parse(value);
    const size = Array.isArray(parsed) ? `${parsed.length} items` : parsed && typeof parsed === "object" ? `${Object.keys(parsed).length} fields` : null;
    if (size) return `${size} · ${value.length > CELL_CHARS ? value.slice(0, CELL_CHARS) + "…" : value}`;
  } catch { /* A non-JSON value keeps its exact preview. */ }
  return null;
}

function readCollapsedChoice(): Record<string, boolean> {
  try {
    return JSON.parse(readStorage(COLUMNS_KEY) ?? "{}");
  } catch {
    return {};
  }
}

function readStorage(key: string): string | null {
  try { return localStorage.getItem(key); } catch { return null; }
}

function writeStorage(key: string, value: string) {
  try { localStorage.setItem(key, value); } catch { /* Private mode or blocked storage: the size just does not persist. */ }
}

function formatValue(value: string | null): string {
  if (value === null) return "NULL";
  try {
    if (/^[\[{]/.test(value)) return JSON.stringify(JSON.parse(value), null, 2);
  } catch { /* Keep the original value when it is not valid JSON. */ }
  return value;
}
