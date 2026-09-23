import type { ResultSet } from "./backend";

const ROW_H = 24;
const HEADER_H = 28;
const GUTTER_MIN = 44;
const OVERSCAN = 8;
const DETAIL_H = 320;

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
  private expanded: { cell: Cell; text: string } | null = null;
  private data: ResultSet | null = null;
  private originalRows: ResultSet["rows"] = [];
  private sort: { column: number; descending: boolean } | null = null;
  private widths: number[] = [];
  private offsets: number[] = [];
  private gutter = GUTTER_MIN;
  private anchor: Cell | null = null;
  private focus: Cell | null = null;
  private frame = 0;

  constructor(root: HTMLElement) {
    this.root = root;
    root.classList.add("grid-root");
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

    this.scroller.addEventListener("scroll", () => this.schedule());
    new ResizeObserver(() => this.schedule()).observe(this.scroller);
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
    this.expanded = null;
    this.data = rs;
    this.originalRows = rs.rows.slice();
    this.sort = null;
    this.anchor = this.focus = null;
    if (!rs.columns.length) {
      this.showMessage("OK", "ok");
      return;
    }
    this.message.hidden = true;
    this.scroller.hidden = false;
    // A short, one-row nested answer is usually the answer itself. Show it
    // immediately in the grid rather than making the person open a preview.
    if (rs.rows.length === 1) {
      const c = rs.rows[0].findIndex((value, index) => value !== null && value.length <= 16_000 && nestedPreview(value, rs.columns[index].type) !== null);
      if (c >= 0) this.expanded = { cell: { r: 0, c }, text: formatValue(rs.rows[0][c]) };
    }
    this.measure();
    this.scroller.scrollTop = 0;
    this.scroller.scrollLeft = 0;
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

  private measure() {
    const rs = this.data!;
    const ctx = document.createElement("canvas").getContext("2d")!;
    const style = getComputedStyle(this.root);
    ctx.font = `12px ${style.getPropertyValue("--mono").trim() || "monospace"}`;
    const sample = rs.rows.slice(0, 300);
    this.widths = rs.columns.map((col, c) => {
      // Header shows the name plus a smaller type label.
      let w = ctx.measureText(col.name).width + ctx.measureText(col.type).width * 0.85 + 30;
      for (const row of sample) {
        const v = row[c];
        const t = v === null ? "NULL" : v.length > 80 ? v.slice(0, 80) : v;
        w = Math.max(w, ctx.measureText(t).width + 20);
      }
      return Math.round(Math.min(Math.max(w, 56), 420));
    });
    this.gutter = Math.max(GUTTER_MIN, Math.round(ctx.measureText(String(rs.rows.length)).width + 20));
    this.layout();
  }

  private layout() {
    let x = this.gutter;
    this.offsets = this.widths.map((w) => {
      const at = x;
      x += w;
      return at;
    });
    const total = this.expanded ? Math.max(x, this.offsets[this.expanded.cell.c] + this.detailWidth()) : x;
    this.sizer.style.width = `${total}px`;
    this.sizer.style.height = `${this.data!.rows.length * ROW_H + (this.expanded ? DETAIL_H : 0)}px`;
    this.header.style.width = `${total}px`;
  }

  private detailWidth() { return Math.max(300, Math.min(800, this.scroller.clientWidth - this.gutter - 24)); }

  private rowTop(r: number) {
    return r * ROW_H + (this.expanded && r > this.expanded.cell.r ? DETAIL_H : 0);
  }

  private rowAt(y: number) {
    if (!this.expanded) return Math.floor(y / ROW_H);
    const edge = (this.expanded.cell.r + 1) * ROW_H;
    return Math.floor((y >= edge + DETAIL_H ? y - DETAIL_H : Math.min(y, edge - 1)) / ROW_H);
  }

  private renderHeader() {
    const rs = this.data!;
    this.header.innerHTML = "";
    const corner = el("div", "grid-cell grid-corner");
    corner.style.width = `${this.gutter}px`;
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
      h.append(name, type, handle);
      h.dataset.c = String(c);
      this.header.append(h);
    });
  }

  private schedule() {
    if (this.frame) return;
    this.frame = requestAnimationFrame(() => {
      this.frame = 0;
      this.render();
    });
  }

  private render() {
    const rs = this.data;
    if (!rs || this.scroller.hidden) return;
    const top = this.scroller.scrollTop;
    const height = this.scroller.clientHeight - HEADER_H;
    const left = this.scroller.scrollLeft;
    const width = this.scroller.clientWidth;
    const r0 = Math.max(0, this.rowAt(top) - OVERSCAN);
    const r1 = Math.min(rs.rows.length, this.rowAt(top + height) + OVERSCAN + 1);
    let c0 = 0;
    while (c0 < this.widths.length - 1 && this.offsets[c0] + this.widths[c0] < left + this.gutter) c0++;
    let c1 = c0;
    while (c1 < this.widths.length && this.offsets[c1] < left + width) c1++;

    const sel = this.selection();
    const frag = document.createDocumentFragment();
    for (let r = r0; r < r1; r++) {
      const row = rs.rows[r];
      const y = this.rowTop(r);
      const g = el("div", "grid-cell grid-gutter");
      g.style.top = `${y}px`;
      g.style.left = `${left}px`;
      g.style.width = `${this.gutter}px`;
      g.textContent = String(r + 1);
      for (let c = c0; c < c1; c++) {
        const v = row[c];
        const cell = el("div", "grid-cell");
        cell.style.top = `${y}px`;
        cell.style.left = `${this.offsets[c]}px`;
        cell.style.width = `${this.widths[c]}px`;
        if (v === null) {
          cell.classList.add("null");
          cell.textContent = "NULL";
        } else {
          const preview = nestedPreview(v, rs.columns[c].type);
          const isOpen = this.expanded?.cell.r === r && this.expanded.cell.c === c;
          cell.textContent = preview ? (isOpen ? preview.replace("▸", "▾").replace(" · open", "") : preview) : (v.length > 500 ? v.slice(0, 500) + "…" : v);
          if (preview) {
            cell.classList.add("nested");
            cell.title = "Double-click or press Enter to inspect the full value";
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
    if (this.expanded && this.expanded.cell.r >= r0 && this.expanded.cell.r < r1) {
      const { cell, text } = this.expanded;
      const detail = el("div", "grid-inline-detail");
      detail.style.top = `${this.rowTop(cell.r) + ROW_H}px`;
      detail.style.left = `${this.offsets[cell.c]}px`;
      detail.style.width = `${this.detailWidth()}px`;
      const head = el("div", "grid-viewer-head");
      const title = el("span", "");
      title.textContent = `${rs.columns[cell.c].name} · row ${cell.r + 1} · Esc to close`;
      const copy = el("button", "grid-viewer-copy");
      copy.textContent = "Copy value";
      copy.addEventListener("click", () => void navigator.clipboard.writeText(text));
      head.append(title, copy);
      const pre = el("pre", "grid-viewer-body");
      pre.textContent = text;
      detail.append(head, pre);
      frag.append(detail);
    }
    this.body.replaceChildren(frag);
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
    if ((e.target as HTMLElement).classList.contains("grid-resize")) return;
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
    this.layout();
    this.renderHeader();
    this.render();
  }

  private openViewer(cell: Cell) {
    if (this.expanded?.cell.r === cell.r && this.expanded.cell.c === cell.c) {
      this.closeViewer();
      return;
    }
    const rs = this.data!;
    const v = rs.rows[cell.r][cell.c];
    const text = formatValue(v);
    this.expanded = { cell, text };
    this.layout();
    this.render();
    this.scroller.focus({ preventScroll: true });
  }

  private closeViewer() {
    if (!this.expanded) return;
    this.expanded = null;
    if (this.data) this.layout();
    this.render();
  }

  private onKey(e: KeyboardEvent) {
    const rs = this.data;
    if (!rs) return;
    if (e.key === "Escape" && this.expanded) {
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
    if (y < s.scrollTop) s.scrollTop = y;
    else if (y + ROW_H > s.scrollTop + viewH) s.scrollTop = y + ROW_H - viewH;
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
      this.layout();
      this.renderHeader();
      this.schedule();
    };
    const up = () => {
      window.removeEventListener("mousemove", move);
      window.removeEventListener("mouseup", up);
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

function nestedPreview(value: string, type: string): string | null {
  if (!(type.includes("STRUCT") || type.includes("MAP") || type.endsWith("[]") || type === "JSON")) return null;
  try {
    const parsed: unknown = JSON.parse(value);
    if (Array.isArray(parsed)) return `▸ ${parsed.length} items · open`;
    if (parsed && typeof parsed === "object") return `▸ ${Object.keys(parsed).length} fields · open`;
  } catch { /* A non-JSON value keeps its exact preview. */ }
  return null;
}

function formatValue(value: string | null): string {
  if (value === null) return "NULL";
  try {
    if (/^[\[{]/.test(value)) return JSON.stringify(JSON.parse(value), null, 2);
  } catch { /* Keep the original value when it is not valid JSON. */ }
  return value;
}
