// The social scheduler's API, as the runner uses it: list connected
// accounts, upload an image, schedule one post for a future time, and read a
// post's status. Nothing here publishes immediately, edits, unschedules or
// deletes, and there is no way to ask it to.

export interface SchedAccount { id: string; platform: string; displayName: string; username: string; status: string }
export interface PostStatus { status: string; url: string; error: string }

/** A post is never sent for a time closer than this, so it can't go out "now". */
export const MIN_LEAD_MS = 5 * 60 * 1000;
export const MAX_AHEAD_MS = 60 * 24 * 60 * 60 * 1000;

export class Scheduler {
  constructor(private base: string, private key: string, private f: typeof fetch = fetch) {}

  private async req<T>(method: string, path: string, body?: unknown): Promise<T> {
    const r = await this.f(this.base.replace(/\/$/, "") + path, {
      method,
      headers: { Authorization: `Bearer ${this.key}`, ...(body ? { "Content-Type": "application/json" } : {}) },
      body: body ? JSON.stringify(body) : undefined,
      signal: AbortSignal.timeout(30_000),
    });
    const j = await r.json().catch(() => null) as Record<string, unknown> | null;
    if (!r.ok) {
      const m = j?.message;
      throw new Error(`the scheduler answered ${r.status}: ${Array.isArray(m) ? m.join("; ") : String(m ?? j?.error ?? "")}`.slice(0, 600));
    }
    return j as T;
  }

  async accounts(): Promise<SchedAccount[]> {
    const j = await this.req<unknown>("GET", "/social-accounts");
    const list = (Array.isArray(j) ? j : (j as { accounts?: unknown[]; data?: unknown[] })?.accounts ?? (j as { data?: unknown[] })?.data ?? []) as Record<string, unknown>[];
    return list.map((a) => ({ id: String(a.id ?? ""), platform: String(a.platform ?? ""), displayName: String(a.displayName ?? ""), username: String(a.username ?? ""), status: String(a.status ?? "") }));
  }

  /** Upload one image; returns the URL to put on a post. */
  async uploadImage(bytes: Uint8Array, mime: string, fileName: string): Promise<string> {
    const j = await this.req<{ urls: { uploadUrl: string; publicUrl: string }[] }>("POST", "/upload-urls", { files: [{ fileName, mimeType: mime }] });
    const u = j.urls?.[0];
    if (!u?.uploadUrl || !u.publicUrl) throw new Error("the scheduler gave no upload address");
    const put = await this.f(u.uploadUrl, { method: "PUT", headers: { "Content-Type": mime }, body: new Blob([bytes as Uint8Array<ArrayBuffer>], { type: mime }), signal: AbortSignal.timeout(60_000) });
    if (!put.ok) throw new Error(`the image upload answered ${put.status}`);
    return u.publicUrl;
  }

  /** Schedule one post on one account for a future time. */
  async schedule(p: { accountId: string; text: string; at: string; mediaUrls: string[]; now?: Date }): Promise<{ postId: string; scheduledAt: string }> {
    const at = Date.parse(p.at);
    const now = (p.now ?? new Date()).getTime();
    if (isNaN(at)) throw new Error(`"${p.at}" isn't a date and time`);
    if (at < now + MIN_LEAD_MS) throw new Error("its time has passed (or is less than 5 minutes away), so it wasn't sent");
    if (at > now + MAX_AHEAD_MS) throw new Error("its time is more than 60 days away, so it wasn't sent");
    const contentType = p.mediaUrls.length === 0 ? "TEXT" : p.mediaUrls.length === 1 ? "IMAGE" : "CAROUSEL";
    const j = await this.req<{ postId?: string; isScheduled?: boolean; scheduledAt?: string; skippedPlatforms?: string[] }>("POST", "/social-posts", {
      accountIds: [p.accountId],
      contentType,
      text: p.text,
      ...(p.mediaUrls.length ? { mediaUrls: p.mediaUrls } : {}),
      scheduledAt: new Date(at).toISOString(),
      timezone: "America/New_York",
    });
    if (!j?.postId) throw new Error("the scheduler didn't return a post id");
    if (j.skippedPlatforms?.length) throw new Error(`the scheduler skipped ${j.skippedPlatforms.join(", ")}`);
    if (j.isScheduled === false) throw new Error(`the scheduler didn't mark post ${j.postId} as scheduled; check it there`);
    return { postId: j.postId, scheduledAt: j.scheduledAt ?? new Date(at).toISOString() };
  }

  async status(postId: string): Promise<PostStatus> {
    const j = await this.req<{ status?: string; platforms?: { status?: string; postUrl?: string; errorMessage?: string }[] }>("GET", `/social-posts/${encodeURIComponent(postId)}`);
    const p = j.platforms?.[0] ?? {};
    return { status: String(j.status ?? ""), url: String(p.postUrl ?? ""), error: String(p.errorMessage ?? "") };
  }
}
