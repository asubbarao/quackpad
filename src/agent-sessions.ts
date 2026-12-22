import { backend } from "./backend";

interface Session {
  source: string;
  session_id: string;
  updated_at: string;
  project_path: string | null;
  latest_request: string | null;
  event_count: number;
}
interface Message {
  timestamp: string | null;
  role: string | null;
  type: string;
  content: string | null;
  tool_name: string | null;
  tool_input: string | null;
  tool_use_id: string | null;
  file_name: string;
  line_number: number;
  project_path: string;
}
const byId = (id: string) => document.getElementById(id)!;
const key = (s: Session) => `${s.source}\0${s.session_id}`;
const messageKey = (m: Message) => `${m.file_name}\0${m.line_number}\0${m.type}\0${m.tool_use_id ?? ""}`;
const shortPath = (path: string | null) => path?.split("/").filter(Boolean).slice(-2).join("/") || "unknown project";

/** Only promote explicit SQL arguments from known query tools. Never guess from tool output. */
function querySql(message: Message): string | null {
  if (!message.tool_input || !message.tool_name || !/(sql|query|quack|duckdb)/i.test(message.tool_name)) return null;
  try {
    const input = JSON.parse(message.tool_input);
    const sql = input?.sql ?? input?.query ?? input?.statement ?? input?.args?.sql ?? input?.request?.sql;
    return typeof sql === "string" && sql.trim() ? sql : null;
  } catch { return null; }
}

export class AgentSessions {
  private panel = byId("agent-sessions-panel");
  private resize = byId("agent-sessions-resize");
  private toggle = byId("agent-sessions-toggle");
  private status = byId("agent-sessions-status");
  private tabs = byId("agent-session-tabs");
  private directory = byId("agent-session-directory");
  private more = byId("agent-session-more") as HTMLButtonElement;
  private heading = byId("agent-session-head");
  private list = byId("agent-session-messages");
  private filters = byId("agent-session-filters");
  private earlier = byId("agent-session-earlier") as HTMLButtonElement;
  private sessions: Session[] = [];
  private open = new Map<string, Session>();
  private active: string | null = null;
  private messages = new Map<string, Message[]>();
  private lastLoadedAt = new Map<string, string>();
  private offsets = new Map<string, number>();
  private hasEarlier = false;
  private filter: "all" | "tools" | "queries" = "queries";
  private busy = false;
  private nextOffset = 0;
  private preferredWidth = 420;

  constructor(private readonly populateQuery: (title: string, sql: string) => Promise<void>) {
    const savedWidth = Number(localStorage.getItem("quackpad.agent-panel-width"));
    this.setWidth(Number.isFinite(savedWidth) && savedWidth >= 260 ? savedWidth : 420);
    this.resize.addEventListener("pointerdown", (event) => {
      if (event.button !== 0) return;
      event.preventDefault();
      this.resize.setPointerCapture(event.pointerId);
      const startX = event.clientX;
      const startWidth = this.panel.getBoundingClientRect().width;
      document.body.classList.add("resizing-agent-panel");
      const move = (next: PointerEvent) => this.setWidth(startWidth + startX - next.clientX);
      const done = () => {
        this.resize.removeEventListener("pointermove", move);
        this.resize.removeEventListener("pointerup", done);
        this.resize.removeEventListener("pointercancel", done);
        document.body.classList.remove("resizing-agent-panel");
        localStorage.setItem("quackpad.agent-panel-width", String(Math.round(this.panel.getBoundingClientRect().width)));
      };
      this.resize.addEventListener("pointermove", move);
      this.resize.addEventListener("pointerup", done);
      this.resize.addEventListener("pointercancel", done);
    });
    this.resize.addEventListener("keydown", (event) => {
      if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
      event.preventDefault();
      this.setWidth(this.panel.getBoundingClientRect().width + (event.key === "ArrowLeft" ? 32 : -32));
      localStorage.setItem("quackpad.agent-panel-width", String(Math.round(this.panel.getBoundingClientRect().width)));
    });
    window.addEventListener("resize", () => this.setWidth(this.preferredWidth));
    new ResizeObserver(() => { if (!this.panel.hidden) this.setWidth(this.preferredWidth); }).observe(document.querySelector("main")!);
    this.toggle.addEventListener("click", () => void this.show(this.panel.hidden));
    byId("agent-sessions-close").addEventListener("click", () => void this.show(false));
    this.earlier.addEventListener("click", () => void this.loadEarlier());
    this.more.addEventListener("click", () => void this.loadMore());
    this.filters.addEventListener("click", (event) => {
      const button = (event.target as HTMLElement).closest<HTMLButtonElement>("button[data-filter]");
      if (!button) return;
      this.filter = button.dataset.filter === "queries" ? "queries" : button.dataset.filter === "tools" ? "tools" : "all";
      this.filters.querySelectorAll("button").forEach((el) => el.setAttribute("aria-pressed", String(el === button)));
      this.renderMessages();
    });
    window.setInterval(() => { if (!this.panel.hidden) void this.refresh(); }, 10000);
  }

  private setWidth(width: number) {
    this.preferredWidth = width;
    const occupied = [...this.panel.parentElement!.children]
      .filter((element) => element !== this.panel && element.tagName !== "MAIN")
      .reduce((total, element) => total + element.getBoundingClientRect().width, 0);
    const maximum = Math.max(260, window.innerWidth - occupied - 640);
    const bounded = Math.min(maximum, Math.max(260, width));
    this.panel.style.setProperty("--agent-panel-width", `${bounded}px`);
    this.resize.setAttribute("aria-valuemax", String(maximum));
    this.resize.setAttribute("aria-valuenow", String(Math.round(bounded)));
  }

  async show(visible: boolean) {
    this.panel.hidden = !visible;
    if (visible) this.setWidth(this.preferredWidth);
    this.toggle.setAttribute("aria-pressed", String(visible));
    if (visible) await this.refresh();
  }

  private async refresh() {
    if (this.busy) return;
    this.busy = true;
    try {
      const first: Session[] = await backend.padAction({ action: "agent_sessions", offset: 0 });
      const merged = new Map<string, Session>();
      for (const session of [...first, ...this.sessions]) merged.set(key(session), session);
      this.sessions = [...merged.values()].sort((a,b) => b.updated_at.localeCompare(a.updated_at));
      this.nextOffset = Math.max(this.nextOffset, first.length);
      if (this.nextOffset <= 50) this.more.hidden = first.length < 50;
      if (!this.open.size) {
        for (const session of this.sessions.slice(0, 4)) this.open.set(key(session), session);
        this.active = this.sessions.length ? key(this.sessions[0]) : null;
      }
      this.status.textContent = this.sessions.length
        ? "Discovered from read_conversations(). Select a session; this view never runs its SQL."
        : "No conversations were found by read_conversations().";
      this.renderDirectory();
      for (const session of this.sessions) if (this.open.has(key(session))) this.open.set(key(session), session);
      this.renderTabs();
      if (this.active) await this.refreshActive();
    } catch (error) {
      this.status.textContent = String(error);
      this.status.classList.add("error");
    } finally { this.busy = false; }
  }

  private async loadMore() {
    this.more.disabled = true;
    try {
      const next: Session[] = await backend.padAction({action:"agent_sessions",offset:this.nextOffset});
      this.nextOffset += next.length;
      const merged = new Map(this.sessions.map(session => [key(session), session]));
      for (const session of next) merged.set(key(session), session);
      this.sessions = [...merged.values()].sort((a,b) => b.updated_at.localeCompare(a.updated_at));
      this.more.hidden = next.length < 50;
      this.renderDirectory();
    } catch(error) { this.status.textContent = String(error); }
    finally { this.more.disabled = false; }
  }

  private renderDirectory() {
    this.directory.replaceChildren();
    for (const session of this.sessions) {
      const button = document.createElement("button");
      button.type = "button";
      button.className = "agent-session-choice";
      button.title = `${session.source} · ${session.session_id}\n${session.project_path ?? ""}`;
      const when = new Date(session.updated_at);
      button.textContent = `${session.source} · ${shortPath(session.project_path)} · ${Number.isNaN(+when) ? session.updated_at : when.toLocaleTimeString()}\n${session.latest_request?.replace(/\s+/g, " ").slice(0, 100) || session.session_id}`;
      button.addEventListener("click", () => void this.openSession(session));
      this.directory.append(button);
    }
  }

  private async openSession(session: Session) {
    const id = key(session);
    this.open.set(id, session);
    this.active = id;
    this.renderTabs();
    this.renderMessages();
    await this.refreshActive();
  }

  private renderTabs() {
    this.tabs.replaceChildren();
    for (const [id, session] of this.open) {
      const tab = document.createElement("button");
      tab.type = "button";
      tab.setAttribute("role", "tab");
      tab.setAttribute("aria-selected", String(id === this.active));
      tab.title = `${session.source} · ${session.session_id}`;
      tab.textContent = `${session.source} · ${shortPath(session.project_path)} · ${session.session_id.slice(0, 8)}`;
      tab.addEventListener("click", () => { this.active = id; this.renderTabs(); this.renderMessages(); void this.refreshActive(); });
      this.tabs.append(tab);
    }
  }

  private async refreshActive() {
    const id = this.active;
    if (!id) return;
    const session = this.open.get(id);
    if (!session) return;
    if (this.lastLoadedAt.get(id) === session.updated_at && this.messages.has(id)) return;
    try {
      const page: { items: Message[]; has_earlier: boolean } = await backend.padAction({
        action: "agent_session_messages", source: session.source, session_id: session.session_id, offset: 0,
      });
      if (this.active !== id) return;
      const known = this.messages.get(id) ?? [];
      const merged = new Map<string, Message>();
      for (const message of [...known, ...page.items]) merged.set(messageKey(message), message);
      this.messages.set(id, [...merged.values()].sort((a, b) =>
        (a.timestamp ?? "").localeCompare(b.timestamp ?? "") || a.file_name.localeCompare(b.file_name) || a.line_number - b.line_number));
      this.lastLoadedAt.set(id, session.updated_at);
      this.hasEarlier = page.has_earlier || (this.offsets.get(id) ?? 0) > 0;
      this.renderMessages();
    } catch (error) { this.heading.textContent = String(error); }
  }

  private async loadEarlier() {
    const id = this.active;
    if (!id) return;
    const session = this.open.get(id)!;
    const offset = (this.offsets.get(id) ?? 0) + 100;
    this.earlier.disabled = true;
    try {
      const page: { items: Message[]; has_earlier: boolean } = await backend.padAction({
        action: "agent_session_messages", source: session.source, session_id: session.session_id, offset,
      });
      if (this.active !== id) return;
      this.offsets.set(id, offset);
      const merged = new Map<string, Message>();
      for (const message of [...page.items, ...(this.messages.get(id) ?? [])]) merged.set(messageKey(message), message);
      this.messages.set(id, [...merged.values()].sort((a, b) =>
        (a.timestamp ?? "").localeCompare(b.timestamp ?? "") || a.file_name.localeCompare(b.file_name) || a.line_number - b.line_number));
      this.hasEarlier = page.has_earlier;
      this.renderMessages();
    } catch (error) { this.heading.textContent = String(error); }
    finally { this.earlier.disabled = false; }
  }

  private renderMessages() {
    const id = this.active;
    const session = id ? this.open.get(id) : null;
    this.heading.textContent = session ? `${session.source} · ${session.session_id}\n${session.project_path ?? ""}` : "Choose a session above.";
    this.filters.hidden = !session;
    this.list.replaceChildren();
    for (const message of (id ? this.messages.get(id) : null) ?? []) {
      if (this.filter === "tools" && !message.tool_name && message.role !== "tool") continue;
      const sql = querySql(message);
      if (this.filter === "queries" && !sql) continue;
      const card = document.createElement("article");
      card.className = "agent-session-message";
      const title = document.createElement("div");
      title.className = "agent-session-meta";
      title.textContent = `${message.role ?? message.type}${message.tool_name ? ` · ${message.tool_name}` : ""} · ${message.timestamp ?? "time unknown"}`;
      card.append(title);
      if (message.tool_input) {
        const input = document.createElement("pre"); input.textContent = sql ?? message.tool_input; card.append(input);
      }
      if (sql) {
        const populate = document.createElement("button");
        populate.type = "button";
        populate.className = "agent-session-populate";
        populate.textContent = "Open query in pad";
        populate.addEventListener("click", async () => {
          populate.disabled = true;
          try {
            await this.populateQuery(`Query from ${session?.source ?? "agent"} ${session?.session_id.slice(0, 8) ?? ""}`, sql);
            this.status.textContent = "Query opened in a new pad. Review or edit it before running.";
          } catch (error) { this.status.textContent = String(error); populate.disabled = false; }
        });
        card.append(populate);
      }
      if (message.content) {
        const content = document.createElement("pre"); content.textContent = message.content; card.append(content);
      }
      this.list.append(card);
    }
    if (session && this.filter === "queries" && !this.list.childElementCount) {
      const empty = document.createElement("p");
      empty.textContent = "No SQL query calls in the loaded messages. Load earlier messages or choose another session.";
      this.list.append(empty);
    }
    this.earlier.hidden = !session || !this.hasEarlier;
  }
}
