import { backend } from "./backend";
import type { CanvasManager } from "./canvas";
import type { ResultGrid } from "./grid";

interface ImageAttachment { name: string; data_url: string }
interface Draft {
  canvas_id: string; revision: number; content_hash: string;
  start_utf16: number | null; end_utf16: number | null;
  run_id: string | null; sql: string;
  cells?: {r0:number;r1:number;c0:number;c1:number} | null;
}
interface Feedback extends Draft {
  id: string; body: string; author: string; resolved: boolean; images: ImageAttachment[];
  run: {id:string;target:string;state:string;row_count:number|null;truncated:boolean|null;
    error:string|null;cells:{columns:{name:string}[];rows:(string|null)[][]}|null}|null;
}
const node = (tag:string,text?:string) => {
  const element=document.createElement(tag); if(text!=null) element.textContent=text; return element;
};

/** Feedback has its own paste target and never changes the SQL model. */
export class FeedbackPanel {
  private panel=document.getElementById("feedback-panel")!;
  private list=document.getElementById("feedback-list")!;
  private form=document.getElementById("feedback-form") as HTMLFormElement;
  private body=document.getElementById("feedback-body") as HTMLTextAreaElement;
  private context=document.getElementById("feedback-context")!;
  private previews=document.getElementById("feedback-images")!;
  private status=document.getElementById("feedback-status")!;
  private draft:Draft|null=null;
  private images:ImageAttachment[]=[];
  private generation=0;
  private preparing=false;
  private pasting=0;
  private submitting=false;
  private listGeneration=0;

  constructor(private canvases:CanvasManager,private grid:ResultGrid) {
    document.getElementById("review-toggle")!.addEventListener("click",()=>this.toggle());
    document.getElementById("feedback-close")!.addEventListener("click",()=>this.toggle(false));
    document.getElementById("feedback-selection")!.addEventListener("click",()=>void this.begin(false));
    document.getElementById("feedback-result")!.addEventListener("click",()=>void this.begin(true));
    document.getElementById("feedback-discard")!.addEventListener("click",()=>this.clear());
    this.form.addEventListener("submit",event=>{event.preventDefault();void this.save();});
    this.body.addEventListener("paste",event=> {
      const files=Array.from(event.clipboardData?.items??[]).filter(i=>i.kind==="file"&&i.type.startsWith("image/")).map(i=>i.getAsFile()).filter((f):f is File=>!!f);
      if (!files.length) return;
      event.preventDefault(); void this.paste(files);
    });
    void backend.on<{id:string}>("canvas-changed",({id})=> {
      if (!this.panel.hidden&&id===this.canvases.activeSnapshot()?.id) void this.refresh();
    });
  }

  activate() { if(!this.panel.hidden) void this.refresh(); }
  toggle(open=this.panel.hidden) {
    this.panel.hidden=!open;
    document.getElementById("review-toggle")!.setAttribute("aria-pressed",String(open));
    if(open) {document.getElementById("runs-panel")!.hidden=true;void this.refresh();}
  }
  private clear() {
    if(this.submitting) return;
    this.generation++;this.draft=null;this.images=[];this.body.value="";
    this.form.hidden=true;this.previews.replaceChildren();this.status.textContent="";
  }
  private async begin(result:boolean) {
    if(this.draft||this.preparing) {this.status.textContent="Save or discard the current note before starting another.";return;}
    this.preparing=true;const generation=this.generation;
    try {
      let draft:Draft;
      if(result) {
        const run=this.canvases.reviewRun();
        if(!run) throw new Error("Run a query or select a run from history first.");
        draft={canvas_id:run.canvas_id,revision:run.revision,content_hash:run.diff_hash,
          start_utf16:run.start,end_utf16:run.end,run_id:run.id,sql:run.sql,cells:this.grid.selectedCells()};
      } else draft=await this.canvases.reviewSelection();
      if(generation!==this.generation) return;
      this.draft=draft;this.form.hidden=false;this.status.textContent="";
      this.context.textContent=`Pad ${draft.canvas_id} · revision ${draft.revision}${draft.run_id?` · run ${draft.run_id}`:""}${draft.cells?" · selected result cells":""}\n${draft.sql}`;
      this.body.focus();
    } catch(error) {this.status.textContent=String(error);} finally {this.preparing=false;}
  }
  private async paste(files:File[]) {
    if(this.submitting) return;
    const generation=this.generation;this.pasting++;
    try {
      for(const file of files) {
        if(generation!==this.generation) return;
        if(file.size>2*1024*1024||!["image/png","image/jpeg","image/webp"].includes(file.type)) throw new Error("Use PNG, JPEG or WebP images up to 2 MiB each.");
        const data_url=await new Promise<string>((resolve,reject)=>{const reader=new FileReader();reader.onload=()=>resolve(String(reader.result));reader.onerror=()=>reject(reader.error);reader.readAsDataURL(file);});
        if(generation!==this.generation) return;
        if(this.images.length>=4) throw new Error("A note supports up to four images.");
        if(this.images.reduce((n,i)=>n+i.data_url.length,0)+data_url.length>5_600_000) throw new Error("Images in one note must total at most 4 MiB.");
        const attachment={name:file.name,data_url};this.images.push(attachment);
        const figure=node("figure");const img=document.createElement("img");img.src=data_url;img.alt=file.name;
        const remove=document.createElement("button");remove.type="button";remove.textContent="Remove image";
        remove.onclick=()=>{if(this.submitting)return;this.images=this.images.filter(i=>i!==attachment);figure.remove();};
        figure.append(img,remove);this.previews.append(figure);
      }
    } catch(error){this.status.textContent=String(error);}finally{this.pasting--;}
  }
  private async save() {
    if(!this.draft||this.submitting) return;
    if(this.pasting) {this.status.textContent="Wait for the image paste to finish.";return;}
    if(!this.body.value.trim()&&!this.images.length) {this.status.textContent="Add a note or image.";return;}
    this.submitting=true;
    this.body.disabled=true;
    const button=this.form.querySelector<HTMLButtonElement>('button[type="submit"]')!;button.disabled=true;
    try {
      await backend.padAction({action:"feedback_add",feedback:{...this.draft,body:this.body.value,images:this.images}});
      this.submitting=false;this.clear();this.status.textContent="Feedback saved.";await this.refresh();
    } catch(error){this.status.textContent=String(error);}finally{this.submitting=false;button.disabled=false;this.body.disabled=false;}
  }
  private async refresh() {
    const generation=++this.listGeneration;const id=this.canvases.activeSnapshot()?.id;
    if(!id){this.list.replaceChildren(node("p","Open a pad to review its SQL and results."));return;}
    try {
      const [notes,head]:[Feedback[],{revision:number}]=await Promise.all([
        backend.padAction({action:"feedback_list",id}),backend.canvasGet(id),
      ]);
      if(generation!==this.listGeneration) return;
      this.list.replaceChildren(...notes.slice().reverse().map(note=>this.card(note,head.revision)));
      if(!notes.length)this.list.append(node("p","No feedback yet. Select SQL or result cells, then add a note."));
    } catch(error){this.status.textContent=String(error);}
  }
  private card(note:Feedback,headRevision:number) {
    const card=node("article");card.className="feedback-card";card.dataset.feedbackId=note.id;
    const historic=note.revision!==headRevision;
    card.append(node("strong",`${note.resolved?"Resolved":"Open"} · revision ${note.revision}${historic?" · earlier SQL version":""}`));
    if(note.run) {
      card.append(node("p",`${note.run.target} · ${note.run.state}${note.run.row_count!=null?` · ${note.run.row_count} rows${note.run.truncated?" (truncated)":""}`:""}`));
      if(note.run.error)card.append(node("pre",note.run.error));
    }
    card.append(node("pre",note.sql),node("p",note.body));
    if(note.run?.cells) {
      const cells=note.run.cells;
      card.append(node("pre",[cells.columns.map(c=>c.name).join("\t"),...cells.rows.map(row=>row.map(v=>v===null?"NULL":v).join("\t"))].join("\n")));
    }
    for(const image of note.images) {
      const img=document.createElement("img");img.src=image.data_url;img.alt=image.name;img.loading="lazy";card.append(img);
    }
    const button=document.createElement("button");button.textContent=note.resolved?"Reopen":"Mark resolved";
    button.onclick=async()=>{button.disabled=true;try{await backend.padAction({action:"feedback_resolve",id:note.canvas_id,feedback_id:note.id,resolved:!note.resolved});await this.refresh();}catch(error){this.status.textContent=String(error);button.disabled=false;}};
    card.append(button);return card;
  }
}
