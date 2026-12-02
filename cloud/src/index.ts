// Sol OS cloud: the console's saves and backups in the owner's own R2 bucket.
// The protocol is docs/cloud.md in the Sol OS repository (API v2); this is its server.
//
// A save belongs to a profile, named by its key (docs/ui.md). R2 holds
// head/<key>/<path> (a unique revision whose metadata is the save's current
// version, size, console, version history and deletion mark),
// data/<key>/<path>/<sha256>/<upload> (the bytes of each version kept),
// backups/<console>/<time>.tar and packs/<console>.pack (box art for a
// card without it, put there by the owner: docs/sold.md).

export interface Env {
	SAVES: R2Bucket;
	SOL_TOKEN?: string;
	VERSIONS_KEPT: number;
	BACKUPS_KEPT: number;
}

const SHA256 = /^[0-9a-f]{64}$/;
const CONSOLE = /^[a-z0-9-]{1,32}$/;
// A profile's name in the cloud: the same characters as a console's id.
const KEY = /^[a-z0-9-]{1,32}$/;
const MTIME = /^[0-9]{1,12}$/;
const BACKUP = /^[0-9TZ-]+(?:-[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12})?\.tar$/;
const PACK = /^[a-z0-9]{1,16}\.pack$/;
const CONTROL = /[\u0000-\u001f\u007f]/;
const MAX_PATH = 512;

// The current version of a save, as its head object's metadata keeps it.
interface Head {
	sha256: string;
	size: string;
	by: string;
	// Versions kept, newest first, comma separated; includes the current one.
	history: string;
	// Immutable data object suffixes, in history order.
	objects: string;
	// When each version was written on the console that uploaded it (Unix seconds,
	// 0 when that console could not tell), in history order.
	times: string;
	deleted?: string;
}

interface Version {
	sha256: string;
	object: string;
	mtime: string;
}

function versions(head: Head | null): Version[] {
	const history = head?.history.split(",").filter(Boolean) ?? [];
	const objects = head?.objects.split(",") ?? [];
	const times = head?.times.split(",") ?? [];
	return history.map((sha256, i) => ({ sha256, object: objects[i] ?? "", mtime: times[i] ?? "0" }));
}

// The time of the save's current version; a deleted save has none.
function stamp(head: Head): string {
	return head.deleted ? "0" : (versions(head)[0]?.mtime ?? "0");
}

export default {
	async fetch(request, env): Promise<Response> {
		const url = new URL(request.url);
		if (url.pathname === "/") return page(url, env);
		// A console that still speaks API v1 gets told so, whatever token it has: nothing of v1 is read any more.
		if (url.pathname === "/v1" || url.pathname.startsWith("/v1/")) {
			return text(410, "this cloud speaks API v2 only: the console needs an update");
		}
		if (!url.pathname.startsWith("/v2/")) return text(404, "not found");
		if (!env.SOL_TOKEN || env.SOL_TOKEN.length < 16) return text(503, "SOL_TOKEN is not set");
		if (!(await authorized(request, env.SOL_TOKEN))) return text(401, "bad token");
		const route = url.pathname.slice("/v2/".length);
		const method = request.method;
		if (route === "ping" && method === "GET") return text(200, "ok");
		if (route === "saves" && method === "GET") return listSaves(env, url.searchParams.get("user"));
		if (route.startsWith("saves/")) {
			const save = saveRoute(route.slice("saves/".length));
			if (typeof save === "string") return text(400, save);
			if (method === "GET") return getSave(env, save, url.searchParams.get("sha256"));
			if (method === "PUT") return putSave(request, env, save);
			if (method === "DELETE") return deleteSave(request, env, save);
			return text(405, "method not allowed");
		}
		if (route === "packs" && method === "GET") return listPacks(env);
		if (route.startsWith("packs/") && method === "GET") return getPack(env, route.slice("packs/".length));
		if (route === "backups" && method === "PUT") return putBackup(request, env);
		if (route === "backups" && method === "GET") return listBackups(env);
		if (route.startsWith("backups/") && method === "GET") return getBackup(env, route.slice("backups/".length));
		return text(404, "not found");
	},
} satisfies ExportedHandler<Env>;

// Box art packs: a line each, NAME SIZE.
async function listPacks(env: Env): Promise<Response> {
	const listed = await env.SAVES.list({ prefix: "packs/" });
	const lines = listed.objects.map((o) => `${o.key.slice("packs/".length)} ${o.size}`);
	return text(200, lines.join("\n"));
}

async function getPack(env: Env, name: string): Promise<Response> {
	if (!PACK.test(name)) return text(400, "bad pack");
	const object = await env.SAVES.get(`packs/${name}`);
	if (!object) return text(404, "no such pack");
	return new Response(object.body, { headers: { "content-length": String(object.size) } });
}

function text(status: number, body: string, headers: Record<string, string> = {}): Response {
	return new Response(body ? body + "\n" : "", {
		status,
		headers: { "content-type": "text/plain; charset=utf-8", ...headers },
	});
}

// The token, compared through its hash so that neither its bytes nor its
// length leak through timing.
async function authorized(request: Request, token: string): Promise<boolean> {
	const digest = (s: string) => crypto.subtle.digest("SHA-256", new TextEncoder().encode(s));
	const got = await digest(request.headers.get("authorization") ?? "");
	const want = await digest(`Bearer ${token}`);
	return crypto.subtle.timingSafeEqual(got, want);
}

function hex(buffer: ArrayBuffer): string {
	return [...new Uint8Array(buffer)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

// A save's path from the URL: <console>/<game>/<file>, each segment
// URL-encoded. Null when it is not one, or could escape its place in R2.
function savePath(encoded: string): string | null {
	const segments = encoded.split("/");
	if (segments.length !== 3) return null;
	const decoded: string[] = [];
	for (const s of segments) {
		let d: string;
		try {
			d = decodeURIComponent(s);
		} catch {
			return null;
		}
		if (!d || d === "." || d === ".." || d.includes("/") || CONTROL.test(d)) return null;
		decoded.push(d);
	}
	const path = decoded.join("/");
	return new TextEncoder().encode(path).byteLength <= MAX_PATH ? path : null;
}

// A save: its profile's key, and its path <console>/<game>/<file>, which the
// profile's saves are told apart by and the lists show without the key.
interface Save {
	key: string;
	path: string;
}

// What follows saves/ in a URL: <key>/<console>/<game>/<file>. The message of
// a 400 when it is not one.
function saveRoute(rest: string): Save | string {
	const slash = rest.indexOf("/");
	const key = slash < 0 ? rest : rest.slice(0, slash);
	if (!KEY.test(key)) return "bad user";
	const path = slash < 0 ? null : savePath(rest.slice(slash + 1));
	return path ? { key, path } : "bad path";
}

// Where a save's objects sit in R2: under its profile's key.
function stored(save: Save): string {
	return `${save.key}/${save.path}`;
}

// The time a console sends with a save: Unix seconds as a decimal number, or none (0)
// when it could not tell. Null when it is not a number.
function mtimeOf(request: Request): string | null {
	const given = request.headers.get("x-sol-mtime");
	if (given === null) return "0";
	return MTIME.test(given) ? String(Number(given)) : null;
}

// One line of the list of saves: hash, size, console that wrote it, time, then the
// path, which may hold spaces.
function line(sha256: string, size: string | number, by: string, mtime: string, path: string): string {
	return `${sha256}\t${size}\t${by}\t${mtime}\t${path}`;
}

async function listAll(env: Env, prefix: string): Promise<R2Object[]> {
	const objects: R2Object[] = [];
	let cursor: string | undefined;
	do {
		const page = await env.SAVES.list({ prefix, cursor, include: ["customMetadata"] });
		objects.push(...page.objects);
		cursor = page.truncated ? page.cursor : undefined;
	} while (cursor);
	return objects;
}

// Every save of one profile, a deleted one with - for its hash: the console has to
// tell a save deleted on purpose from one the cloud never had (a new bucket, say).
async function listSaves(env: Env, user: string | null): Promise<Response> {
	if (user === null || !KEY.test(user)) return text(400, "bad user");
	const prefix = `head/${user}/`;
	// A name that is not <console>/<game>/<file> after the key is not a save of this profile's.
	const heads = (await listAll(env, prefix)).filter((o) => o.key.slice(prefix.length).split("/").length === 3);
	const lines = heads.map((o) => {
		const h = o.customMetadata as unknown as Head;
		return line(h.deleted ? "-" : h.sha256, h.size, h.by, stamp(h), o.key.slice(prefix.length));
	});
	return text(200, lines.join("\n"));
}

// The save's head object, and its version in the cloud: its hash, or "none"
// when there is no save or it was deleted.
async function current(env: Env, save: Save): Promise<[R2Object | null, Head | null, string]> {
	const object = await env.SAVES.head(`head/${stored(save)}`);
	const head = object ? (object.customMetadata as unknown as Head) : null;
	return [object, head, head && !head.deleted ? head.sha256 : "none"];
}

async function getSave(env: Env, save: Save, wanted: string | null): Promise<Response> {
	const [, head, now] = await current(env, save);
	if (!head) return text(404, "no such save");
	const sha256 = wanted ?? now;
	const version = versions(head).find((v) => v.sha256 === sha256);
	if (sha256 === "none" || !version) return text(404, "no such version");
	const data = await env.SAVES.get(`data/${stored(save)}/${version.object}`);
	if (!data) return text(404, "no such version");
	return new Response(data.body, {
		headers: {
			"content-type": "application/octet-stream",
			"content-length": String(data.size),
			"x-sol-sha256": sha256,
			"x-sol-mtime": version.mtime,
		},
	});
}

// The console sending a write, and the version of the save it last saw in
// the cloud (a backup has none).
function writer(request: Request, withBase = true): { by: string; base: string } | string {
	const by = request.headers.get("x-sol-console") ?? "";
	const base = request.headers.get("x-sol-base") ?? "";
	if (!CONSOLE.test(by)) return "bad X-Sol-Console";
	if (withBase && base !== "none" && !SHA256.test(base)) return "bad X-Sol-Base";
	return { by, base };
}

// What 409 says: the cloud's version, as a line of the list (empty when there
// is none), so the console can tell a conflict from a race.
function conflict(head: Head | null, now: string, save: Save): Response {
	return text(409, head && now !== "none" ? line(head.sha256, head.size, head.by, stamp(head), save.path) : "");
}

// Writes the head, but only over the one read before (or where there was
// none), so two consoles writing at once cannot both win.
async function writeHead(env: Env, save: Save, before: R2Object | null, head: Head): Promise<boolean> {
	const onlyIf = before ? { etagMatches: before.etag } : new Headers({ "if-none-match": "*" });
	// ETags describe the body, not custom metadata. Every revision needs a different body,
	// including a deletion or a return to an earlier hash (otherwise a stale writer can win).
	const written = await env.SAVES.put(`head/${stored(save)}`, crypto.randomUUID(), { customMetadata: { ...head }, onlyIf });
	return written !== null;
}

async function putSave(request: Request, env: Env, save: Save): Promise<Response> {
	const w = writer(request);
	if (typeof w === "string") return text(400, w);
	const sha256 = (request.headers.get("x-sol-sha256") ?? "").toLowerCase();
	if (!SHA256.test(sha256)) return text(400, "bad X-Sol-Sha256");
	const mtime = mtimeOf(request);
	if (mtime === null) return text(400, "bad X-Sol-Mtime");
	const body = await request.arrayBuffer();
	if (hex(await crypto.subtle.digest("SHA-256", body)) !== sha256) return text(400, "body does not match X-Sol-Sha256");

	const [object, head, now] = await current(env, save);
	// Already there: a retry after a lost answer, or the same save from elsewhere. It keeps the time it has.
	if (now === sha256) return text(200, line(sha256, body.byteLength, head!.by, stamp(head!), save.path));
	if (now !== w.base) return conflict(head, now, save);

	const old = versions(head);
	// Each upload owns its object. A losing writer or a delayed history cleanup must never
	// remove bytes another writer just published under the same content hash.
	const objectName = `${sha256}/${crypto.randomUUID()}`;
	const history = [{ sha256, object: objectName, mtime }, ...old.filter((v) => v.sha256 !== sha256)].slice(0, env.VERSIONS_KEPT);
	await env.SAVES.put(`data/${stored(save)}/${objectName}`, body);
	const next: Head = {
		sha256, size: String(body.byteLength), by: w.by,
		history: history.map((v) => v.sha256).join(","),
		objects: history.map((v) => v.object).join(","),
		times: history.map((v) => v.mtime).join(","),
	};
	if (!(await writeHead(env, save, object, next))) {
		await env.SAVES.delete(`data/${stored(save)}/${objectName}`);
		const [, winner, won] = await current(env, save);
		return conflict(winner, won, save);
	}
	const dropped = old.filter((v) => !history.some((kept) => kept.object === v.object));
	if (dropped.length) await env.SAVES.delete(dropped.map((v) => `data/${stored(save)}/${v.object}`));
	return text(200, line(sha256, body.byteLength, w.by, mtime, save.path));
}

// Deleting keeps the history, so the versions can still be fetched by hash.
async function deleteSave(request: Request, env: Env, save: Save): Promise<Response> {
	const w = writer(request);
	if (typeof w === "string") return text(400, w);
	const [object, head, now] = await current(env, save);
	if (now === "none") return text(200, "");
	if (now !== w.base) return conflict(head, now, save);
	const next: Head = { ...head!, sha256: "", size: "0", by: w.by, deleted: "1" };
	if (!(await writeHead(env, save, object, next))) {
		const [, winner, won] = await current(env, save);
		return conflict(winner, won, save);
	}
	return text(200, "");
}

// R2 checks the checksum while the backup streams in. A unique upload id keeps two
// backups in the same millisecond, or a failed one's cleanup, from overwriting each other.
async function putBackup(request: Request, env: Env): Promise<Response> {
	const w = writer(request, false);
	if (typeof w === "string") return text(400, w);
	const sha256 = (request.headers.get("x-sol-sha256") ?? "").toLowerCase();
	if (!SHA256.test(sha256)) return text(400, "bad X-Sol-Sha256");
	const length = Number(request.headers.get("content-length"));
	if (!request.body || !Number.isSafeInteger(length) || length <= 0) return text(411, "length required");

	const name = `${w.by}/${new Date().toISOString().replace(/[:.]/g, "-")}-${crypto.randomUUID()}.tar`;
	const fixed = new FixedLengthStream(length);
	const abort = new AbortController();
	const piping = request.body.pipeTo(fixed.writable, { signal: abort.signal });
	const storing = env.SAVES.put(`backups/${name}`, fixed.readable, {
		sha256, customMetadata: { sha256, by: w.by },
	}).catch((error: unknown) => { abort.abort(); throw error; });
	// Attach rejection handlers at once, and let storage finish before deleting a failed upload.
	const results = await Promise.allSettled([piping, storing]);
	if (results.some((r) => r.status === "rejected")) {
		await env.SAVES.delete(`backups/${name}`);
		return text(400, "body does not match Content-Length or X-Sol-Sha256");
	}

	const kept = (await listAll(env, `backups/${w.by}/`)).map((o) => o.key).sort().reverse();
	const old = kept.slice(env.BACKUPS_KEPT);
	if (old.length) await env.SAVES.delete(old);
	return text(201, name);
}

async function listBackups(env: Env): Promise<Response> {
	const objects = (await listAll(env, "backups/")).sort((a, b) => (a.key < b.key ? -1 : 1));
	const lines = objects.map((o) => {
		const m = o.customMetadata ?? {};
		return `${m.sha256 ?? ""}\t${o.size}\t${m.by ?? ""}\t${o.key.slice("backups/".length)}`;
	});
	return text(200, lines.join("\n"));
}

async function getBackup(env: Env, name: string): Promise<Response> {
	const [by, file, ...rest] = name.split("/");
	if (rest.length || !CONSOLE.test(by ?? "") || !BACKUP.test(file ?? "")) return text(400, "bad backup name");
	const data = await env.SAVES.get(`backups/${by}/${file}`);
	if (!data) return text(404, "no such backup");
	return new Response(data.body, {
		headers: {
			"content-type": "application/x-tar",
			"content-length": String(data.size),
			"x-sol-sha256": data.customMetadata?.sha256 ?? "",
		},
	});
}

// What someone opening the Worker's address sees: that it works, and what
// to give the console. Nothing here needs the token or shows any data.
function page(url: URL, env: Env): Response {
	const ready = !!env.SOL_TOKEN && env.SOL_TOKEN.length >= 16;
	const status = ready
		? `<p>Chmura działa. W WebUI konsoli, w zakładce <b>Konsola</b>, wybierz <b>Cloudflare</b> i wpisz:</p>
<dl><dt>Adres</dt><dd><code>${url.origin}</code></dd><dt>Token</dt><dd>podany przy wdrożeniu</dd></dl>`
		: `<p class="warn">Brakuje tokenu. W panelu Cloudflare otwórz tego Workera, <b>Settings › Variables and Secrets</b>,
i dodaj sekret <code>SOL_TOKEN</code> (co najmniej 16 znaków).</p>`;
	const html = `<!doctype html>
<html lang="pl"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<title>Chmura Sol</title>
<style>
:root { --ink: #16120e; --paper: #f6f3ee; --accent: #ff6a13; --muted: #6b645c; color-scheme: light dark; }
@media (prefers-color-scheme: dark) { :root { --ink: #f6f3ee; --paper: #16120e; --muted: #a39b91; } }
body { margin: 0; background: var(--paper); color: var(--ink); font: 17px/1.5 system-ui, sans-serif; }
main { max-width: 36rem; margin: 0 auto; padding: 3rem 1rem; }
h1 { font-size: 1.6rem; margin: 0 0 1rem; }
dl { display: grid; grid-template-columns: auto 1fr; gap: .4rem 1rem; } dt { color: var(--muted); } dd { margin: 0; }
code { overflow-wrap: anywhere; } .warn { border-left: 3px solid var(--accent); padding-left: .8rem; }
small { color: var(--muted); }
</style></head>
<body><main><h1>Chmura Sol</h1>${status}
<p><small>Zapisy i kopie zapasowe konsoli Sol w Twoim własnym buckecie R2. Ta strona niczego z nich nie pokazuje.</small></p>
</main></body></html>`;
	return new Response(html, { headers: { "content-type": "text/html; charset=utf-8" } });
}
