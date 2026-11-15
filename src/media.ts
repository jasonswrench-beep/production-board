// The board's image library on screen: thumbnails, adding an image, and a
// picker for choosing a post's images. The files live on the server; the
// web page loads them directly, the desktop window through the app.

import { $, call, el, errText, isWeb } from "./shared";

export interface MediaItem { id: string; name: string; tags: string[]; mime: string; size: number; addedAt: string }

let items: MediaItem[] = [];
const cache = new Map<string, Promise<string>>();
let reauth: (() => Promise<boolean>) | null = null;

export function setMedia(m: MediaItem[] | undefined) { items = m || []; }
export function mediaItems() { return items; }
export function mediaName(id: string) { return items.find((m) => m.id === id)?.name ?? "Image no longer in the library"; }
export function setReauth(f: () => Promise<boolean>) { reauth = f; }

function source(id: string): Promise<string> {
  if (isWeb) return Promise.resolve("/api/media/" + encodeURIComponent(id));
  if (!cache.has(id)) cache.set(id, call<string>("media_data", { id }).catch((e) => { cache.delete(id); throw e; }));
  return cache.get(id)!;
}

/** A thumbnail that loads itself. */
export function thumb(id: string, cls = "mthumb"): HTMLElement {
  const box = el("span", cls);
  const img = el("img"); img.alt = mediaName(id); img.loading = "lazy"; img.decoding = "async";
  box.appendChild(img);
  source(id).then((s) => { img.src = s; }).catch(() => { box.classList.add("broken"); box.title = "Couldn't load the image"; });
  return box;
}

/** Add an image: the desktop opens a file picker; the web page uses one too. */
export async function addImage(name: string, tags: string[]): Promise<MediaItem | null> {
  if (!isWeb) return call<MediaItem | null>("media_upload", { name, tags });
  const file = await new Promise<File | null>((res) => {
    const inp = el("input"); inp.type = "file"; inp.accept = "image/png,image/jpeg,image/webp,image/gif";
    inp.addEventListener("change", () => res(inp.files?.[0] ?? null));
    inp.addEventListener("cancel", () => res(null));
    inp.click();
  });
  if (!file) return null;
  const send = () => fetch("/api/media/upload", {
    method: "POST", credentials: "same-origin", body: file,
    headers: { "Content-Type": file.type || "application/octet-stream", "X-Name": encodeURIComponent(name || file.name.replace(/\.[^.]+$/, "")), "X-Tags": encodeURIComponent(tags.join(",")) },
  });
  let r = await send();
  let j = await r.json().catch(() => null);
  if (r.status === 401 && j?.reauth && reauth && (await reauth())) { r = await send(); j = await r.json().catch(() => null); }
  if (!r.ok) throw (j && j.error) || "The server didn't take the image.";
  return j as MediaItem;
}

/** Let him choose up to four images for a post. Resolves with the ids, or null if cancelled. */
export function pickImages(current: string[], hint: string): Promise<string[] | null> {
  return new Promise((resolve) => {
    const dlg = $<HTMLDialogElement>("mdlg");
    const grid = $("m-grid"); grid.textContent = "";
    $("m-hint").textContent = hint;
    const chosen = new Set(current);
    const msg = $("m-msg"); msg.hidden = true;
    if (!items.length) grid.appendChild(el("p", "none", "The library is empty. Add images under Agents, Image library."));
    for (const m of items) {
      const lab = el("label", "mpick");
      const box = el("input"); box.type = "checkbox"; box.checked = chosen.has(m.id);
      box.addEventListener("change", () => {
        if (box.checked && chosen.size >= 4) { box.checked = false; msg.textContent = "At most 4 images on one post."; msg.hidden = false; return; }
        if (box.checked) chosen.add(m.id); else chosen.delete(m.id);
        msg.hidden = true;
      });
      lab.append(box, thumb(m.id), el("span", "mname", m.name), el("span", "mtags", m.tags.join(", ")));
      grid.appendChild(lab);
    }
    let done = false;
    const finish = (v: string[] | null) => { if (done) return; done = true; dlg.close(); resolve(v); };
    $("m-ok").onclick = () => finish(items.filter((m) => chosen.has(m.id)).map((m) => m.id));
    $("m-none").onclick = () => finish([]);
    $("m-cancel").onclick = () => finish(null);
    dlg.onclose = () => finish(null);
    dlg.showModal();
  });
}

/** The library section of the Agents screen. */
export function renderLibrary(host: HTMLElement, refresh: () => Promise<void>) {
  host.textContent = "";
  const grid = el("ul", "mlib");
  if (!items.length) grid.appendChild(el("li", "none", "No images yet."));
  for (const m of items) {
    const li = el("li", "mitem");
    li.appendChild(thumb(m.id));
    const name = el("input"); name.value = m.name; name.maxLength = 120; name.setAttribute("aria-label", "Image name");
    const tags = el("input"); tags.value = m.tags.join(", "); tags.placeholder = "Tags, e.g. a pen name"; tags.setAttribute("aria-label", "Image tags");
    const save = el("button", "btn small", "Save"); save.type = "button";
    const rm = el("button", "btn small quiet danger", "Remove"); rm.type = "button";
    const msg = el("p", "msg"); msg.hidden = true;
    const run = async (cmd: string, args: Record<string, unknown>) => {
      msg.hidden = true;
      try {
        if (isWeb) await call(cmd, args); else await call("agent_command", { cmd, args });
        await refresh();
      } catch (e) {
        if (isWeb && e && typeof e === "object" && "reauth" in e && reauth && (await reauth())) { await call(cmd, args); await refresh(); return; }
        msg.textContent = errText(e); msg.hidden = false;
      }
    };
    save.addEventListener("click", () => void run("update_media", { id: m.id, name: name.value, tags: tags.value.split(",").map((t) => t.trim()).filter(Boolean) }));
    rm.addEventListener("click", () => {
      if (rm.dataset.sure !== "1") { rm.dataset.sure = "1"; rm.textContent = "Remove? Click again"; return; }
      void run("remove_media", { id: m.id });
    });
    const f = el("div", "mfields"); f.append(name, tags);
    const a = el("div", "inline"); a.append(save, rm);
    li.append(f, a, msg);
    grid.appendChild(li);
  }
  host.appendChild(grid);
  const add = el("div", "madd");
  const n = el("input"); n.placeholder = "Name (optional)"; n.setAttribute("aria-label", "New image name");
  const t = el("input"); t.placeholder = "Tags, e.g. Rowan Vale"; t.setAttribute("aria-label", "New image tags");
  const b = el("button", "btn small", "Add image"); b.type = "button";
  const msg = el("p", "msg"); msg.hidden = true;
  b.addEventListener("click", async () => {
    msg.hidden = true; b.disabled = true;
    try {
      const m = await addImage(n.value.trim(), t.value.split(",").map((x) => x.trim()).filter(Boolean));
      if (m) { n.value = ""; await refresh(); msg.textContent = `Added "${m.name}".`; msg.classList.add("ok"); msg.hidden = false; }
    } catch (e) { msg.classList.remove("ok"); msg.textContent = errText(e); msg.hidden = false; }
    b.disabled = false;
  });
  add.append(n, t, b);
  host.append(add, msg);
}
