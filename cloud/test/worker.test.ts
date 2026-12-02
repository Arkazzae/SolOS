import { env, exports } from "cloudflare:workers";
import { beforeEach, describe, expect, it, vi } from "vitest";
import worker from "../src/index";
import type { Env } from "../src/index";

const ORIGIN = "https://sol-cloud.example.workers.dev";
const AUTH = { authorization: "Bearer test-token-0123456789" };
const SRAM = "snes/Super%20Mario%20World/sram";

// Storage is shared by the tests of a file: each starts with an empty bucket.
beforeEach(async () => {
	let listed: R2Objects;
	do {
		listed = await env.SAVES.list();
		if (listed.objects.length) await env.SAVES.delete(listed.objects.map((o) => o.key));
	} while (listed.truncated);
});

async function sha(body: string): Promise<string> {
	const d = await crypto.subtle.digest("SHA-256", new TextEncoder().encode(body));
	return [...new Uint8Array(d)].map((b) => b.toString(16).padStart(2, "0")).join("");
}

function call(path: string, init: RequestInit = {}): Promise<Response> {
	return exports.default.fetch(new Request(ORIGIN + path, { ...init, headers: { ...AUTH, ...init.headers } }));
}

// A save's address: the profile's key, then its path. Everything below is profile p1's unless it says otherwise.
function at(path: string, user = "p1"): string {
	return `/v2/saves/${user}/${path}`;
}

interface Options {
	user?: string;
	mtime?: string;
}

async function put(path: string, body: string, base: string, by = "sol-a", directEnv?: Env, opts: Options = {}): Promise<Response> {
	const headers: Record<string, string> = { "x-sol-console": by, "x-sol-base": base, "x-sol-sha256": await sha(body) };
	if (opts.mtime !== undefined) headers["x-sol-mtime"] = opts.mtime;
	if (directEnv) {
		return worker.fetch(new Request(ORIGIN + at(path, opts.user), {
			method: "PUT", body, headers: { ...AUTH, ...headers },
		}), directEnv);
	}
	return call(at(path, opts.user), { method: "PUT", body, headers });
}

function del(path: string, base: string, by = "sol-a", user = "p1"): Promise<Response> {
	return call(at(path, user), { method: "DELETE", headers: { "x-sol-console": by, "x-sol-base": base } });
}

function withBucket(overrides: Partial<Pick<R2Bucket, "head" | "delete">>): Env {
	return { ...env, SAVES: new Proxy(env.SAVES, {
		get(target, property) {
			const value = Reflect.get(overrides, property) ?? Reflect.get(target, property, target);
			return typeof value === "function" ? value.bind(target) : value;
		},
	}) };
}

async function dataObjects(user = "p1"): Promise<R2Object[]> {
	return (await env.SAVES.list({ prefix: `data/${user}/snes/Super Mario World/sram/` })).objects;
}

// The lines of one profile's list of saves.
async function manifest(user = "p1"): Promise<string[]> {
	const r = await call(`/v2/saves?user=${user}`);
	expect(r.status).toBe(200);
	return (await r.text()).split("\n").filter(Boolean);
}

describe("access", () => {
	it("serves the status page without the token", async () => {
		const r = await exports.default.fetch(ORIGIN + "/");
		expect(r.status).toBe(200);
		const html = await r.text();
		expect(html).toContain("Chmura działa");
		expect(html).toContain(ORIGIN);
	});

	it("refuses a missing or wrong token", async () => {
		const none = await exports.default.fetch(ORIGIN + "/v2/ping");
		expect(none.status).toBe(401);
		await none.text();
		const wrong = await exports.default.fetch(ORIGIN + "/v2/ping", { headers: { authorization: "Bearer nope" } });
		expect(wrong.status).toBe(401);
		await wrong.text();
		const ok = await call("/v2/ping");
		expect(ok.status).toBe(200);
		expect(await ok.text()).toBe("ok\n");
	});

	it("refuses everything until a token is set", async () => {
		const unset = { ...env, SOL_TOKEN: undefined };
		const r = await worker.fetch(new Request(ORIGIN + "/v2/ping", { headers: AUTH }), unset);
		expect(r.status).toBe(503);
		await r.text();
		const short = await worker.fetch(new Request(ORIGIN + "/v2/ping", { headers: AUTH }), { ...env, SOL_TOKEN: "short" });
		expect(short.status).toBe(503);
		await short.text();
		const page = await worker.fetch(new Request(ORIGIN + "/"), unset);
		expect(await page.text()).toContain("SOL_TOKEN");
	});

	it("refuses paths that are not console/game/file or could escape", async () => {
		for (const path of ["snes/sram", "snes/a/b/sram", "snes/../sram", "snes/./x", "snes//sram", "snes/a%2Fb/sram",
			"snes/a%09b/sram", "snes/a%0Ab/sram", "snes/%E0%A4%A/sram", `snes/${"x".repeat(600)}/sram`]) {
			const r = await put(path, "x", "none");
			expect(r.status, path).toBe(400);
			await r.text();
		}
	});

	it("answers every call to /v1 with 410 and a line that says the console needs an update", async () => {
		const asked: [string, string, Record<string, string>][] = [
			["GET", "/v1/ping", AUTH], ["GET", "/v1/saves", AUTH], ["PUT", `/v1/saves/${SRAM}`, AUTH],
			["DELETE", `/v1/saves/${SRAM}`, AUTH], ["GET", "/v1/backups", AUTH], ["GET", "/v1/packs", AUTH],
			["GET", "/v1/ping", {}], ["GET", "/v1/ping", { authorization: "Bearer nope" }], ["GET", "/v1", {}],
		];
		for (const [method, path, headers] of asked) {
			const r = await exports.default.fetch(new Request(ORIGIN + path, { method, headers }));
			expect(r.status, `${method} ${path}`).toBe(410);
			const lines = (await r.text()).split("\n").filter(Boolean);
			expect(lines).toHaveLength(1);
			expect(lines[0]).toContain("update");
		}
		expect(await manifest()).toEqual([]);
	});

	it("refuses a profile's key that is not 1 to 32 of a-z, 0-9 and -", async () => {
		for (const user of ["", "Ania", "a_b", "a.b", "a%20b", "ania!", "zażółć", "x".repeat(33)]) {
			const body = await sha("x");
			const put = await call(`/v2/saves/${user}/${SRAM}`, {
				method: "PUT", body: "x", headers: { "x-sol-console": "sol-a", "x-sol-base": "none", "x-sol-sha256": body },
			});
			expect(put.status, user).toBe(400);
			expect(await put.text()).toContain("bad user");
			expect((await call(`/v2/saves/${user}/${SRAM}`)).status, user).toBe(400);
			expect((await del(SRAM, "none", "sol-a", user)).status, user).toBe(400);
			expect((await call(`/v2/saves?user=${user}`)).status, user).toBe(400);
		}
		expect((await call("/v2/saves")).status).toBe(400);
		expect((await call("/v2/saves?user=")).status).toBe(400);
		for (const user of ["a", "p1", "ania-2", "-", "x".repeat(32)]) {
			const r = await put(SRAM, "x", "none", "sol-a", undefined, { user });
			expect(r.status, user).toBe(200);
			await r.text();
		}
		// Nothing was stored for the refused ones.
		expect((await env.SAVES.list({ prefix: "head/" })).objects).toHaveLength(5);
	});

	it("wants the key in front of a save's path", async () => {
		// API v1's address is a profile's key and a console with one folder missing.
		for (const path of ["/v2/saves/snes/Super%20Mario%20World/sram", "/v2/saves/p1/snes/sram", "/v2/saves/p1", "/v2/saves/p1/",
			"/v2/saves/", "/v2/saves/p1/snes/a/b/sram"]) {
			const r = await call(path);
			expect(r.status, path).toBe(400);
			await r.text();
		}
	});

	it("needs the console's id on a write", async () => {
		const r = await call(`${at(SRAM)}`, {
			method: "PUT",
			body: "x",
			headers: { "x-sol-base": "none", "x-sol-sha256": await sha("x") },
		});
		expect(r.status).toBe(400);
		expect(await r.text()).toContain("X-Sol-Console");
	});
});

describe("saves", () => {
	it("rejects a stale replacement even when both writers read the same head", async () => {
		await (await put(SRAM, "v1", "none")).text();
		let release!: () => void;
		const ready = new Promise<void>((resolve) => { release = resolve; });
		let reads = 0;
		const directEnv = withBucket({
			async head(key) {
				const snapshot = await env.SAVES.head(key);
				if (key.startsWith("head/") && ++reads <= 2) {
					if (reads === 2) release();
					await ready;
				}
				return snapshot;
			},
		});
		const base = await sha("v1");
		const replies = await Promise.all([
			put(SRAM, "from a", base, "sol-a", directEnv),
			put(SRAM, "from b", base, "sol-b", directEnv),
		]);
		await Promise.all(replies.map((r) => r.text()));
		expect(replies.map((r) => r.status).sort()).toEqual([200, 409]);
		expect(await dataObjects()).toHaveLength(2);
	});

	it("does not let delayed pruning delete a newly uploaded copy of the same hash", async () => {
		await (await put(SRAM, "v1", "none")).text();
		await (await put(SRAM, "v2", await sha("v1"))).text();
		let pruning!: () => void;
		const started = new Promise<void>((resolve) => { pruning = resolve; });
		let release!: () => void;
		const ready = new Promise<void>((resolve) => { release = resolve; });
		const directEnv = withBucket({
			async delete(keys) {
				pruning();
				await ready;
				await env.SAVES.delete(keys);
			},
		});
		const delayed = put(SRAM, "v3", await sha("v2"), "sol-a", directEnv);
		await started;
		try {
			const resurrected = await put(SRAM, "v1", await sha("v3"));
			expect(resurrected.status).toBe(200);
			await resurrected.text();
		} finally {
			release();
		}
		expect((await delayed).status).toBe(200);
		await (await delayed).text();
		const got = await call(`${at(SRAM)}`);
		expect(got.status).toBe(200);
		expect(await got.text()).toBe("v1");
		expect(await dataObjects()).toHaveLength(2);
	});

	it("stores a new save, lists it and gives it back", async () => {
		const r = await put(SRAM, "save one", "none");
		expect(r.status).toBe(200);
		const h = await sha("save one");
		expect(await r.text()).toBe(`${h}\t8\tsol-a\t0\tsnes/Super Mario World/sram\n`);
		expect(await manifest()).toEqual([`${h}\t8\tsol-a\t0\tsnes/Super Mario World/sram`]);
		const got = await call(`${at(SRAM)}`);
		expect(got.status).toBe(200);
		expect(got.headers.get("x-sol-sha256")).toBe(h);
		expect(await got.text()).toBe("save one");
	});

	it("refuses a body that does not match its hash", async () => {
		const r = await call(`${at(SRAM)}`, {
			method: "PUT",
			body: "save one",
			headers: { "x-sol-console": "sol-a", "x-sol-base": "none", "x-sol-sha256": await sha("other") },
		});
		expect(r.status).toBe(400);
		await r.text();
		expect(await manifest()).toEqual([]);
	});

	it("answers 409 with its own version when the console's base is stale", async () => {
		await (await put(SRAM, "from a", "none", "sol-a")).text();
		const r = await put(SRAM, "from b", "none", "sol-b");
		expect(r.status).toBe(409);
		expect(await r.text()).toBe(`${await sha("from a")}\t6\tsol-a\t0\tsnes/Super Mario World/sram\n`);
		const stale = await put(SRAM, "from b", await sha("something else"), "sol-b");
		expect(stale.status).toBe(409);
		await stale.text();
	});

	it("takes the same bytes again as done, whatever the base", async () => {
		await (await put(SRAM, "same", "none")).text();
		const again = await put(SRAM, "same", "none", "sol-b");
		expect(again.status).toBe(200);
		await again.text();
	});

	it("replaces a save when the base is the current version", async () => {
		await (await put(SRAM, "v1", "none")).text();
		const r = await put(SRAM, "v2", await sha("v1"));
		expect(r.status).toBe(200);
		await r.text();
		const got = await call(`${at(SRAM)}`);
		expect(await got.text()).toBe("v2");
	});

	it("keeps VERSIONS_KEPT versions and drops older ones", async () => {
		await (await put(SRAM, "v1", "none")).text();
		await (await put(SRAM, "v2", await sha("v1"))).text();
		await (await put(SRAM, "v3", await sha("v2"))).text();
		const v1 = await call(`${at(SRAM)}?sha256=${await sha("v1")}`);
		expect(v1.status).toBe(404);
		await v1.text();
		const objects = await dataObjects();
		expect(objects).toHaveLength(2);
		const dropped = await sha("v1");
		expect(objects.some((o) => o.key.includes(dropped))).toBe(false);
		const v2 = await call(`${at(SRAM)}?sha256=${await sha("v2")}`);
		expect(v2.status).toBe(200);
		expect(await v2.text()).toBe("v2");
	});

	it("deletes only from the current version, keeping the history", async () => {
		await (await put(SRAM, "v1", "none")).text();
		const stale = await del(SRAM, "none");
		expect(stale.status).toBe(409);
		await stale.text();
		const r = await del(SRAM, await sha("v1"), "sol-b");
		expect(r.status).toBe(200);
		await r.text();
		expect(await manifest()).toEqual(["-\t0\tsol-b\t0\tsnes/Super Mario World/sram"]);
		const gone = await call(`${at(SRAM)}`);
		expect(gone.status).toBe(404);
		await gone.text();
		const old = await call(`${at(SRAM)}?sha256=${await sha("v1")}`);
		expect(await old.text()).toBe("v1");
		const twice = await del(SRAM, await sha("v1"));
		expect(twice.status).toBe(200);
		await twice.text();
		const back = await put(SRAM, "v2", "none");
		expect(back.status).toBe(200);
		await back.text();
	});

	it("lets only one of two consoles creating a save at once win", async () => {
		const [a, b] = await Promise.all([put(SRAM, "from a", "none", "sol-a"), put(SRAM, "from b", "none", "sol-b")]);
		expect([a.status, b.status].sort()).toEqual([200, 409]);
		await a.text();
		await b.text();
		const lines = await manifest();
		expect(lines).toHaveLength(1);
		const winner = a.status === 200 ? "from a" : "from b";
		expect(lines[0]).toContain(await sha(winner));
		// The loser's bytes are not left behind.
		const objects = await dataObjects();
		expect(objects).toHaveLength(1);
		const stored = await env.SAVES.get(objects[0].key);
		expect(await stored!.text()).toBe(winner);
	});

	it("lets only one of two consoles replacing a save at once win", async () => {
		await (await put(SRAM, "v1", "none")).text();
		const base = await sha("v1");
		const [a, b] = await Promise.all([put(SRAM, "from a", base, "sol-a"), put(SRAM, "from b", base, "sol-b")]);
		expect([a.status, b.status].sort()).toEqual([200, 409]);
		await a.text();
		await b.text();
	});
});

describe("profiles", () => {
	const ANIA = { user: "ania" };
	const BOB = { user: "bob" };

	it("keeps two profiles' saves with the same path apart", async () => {
		const a = await put(SRAM, "ania's", "none", "sol-a", undefined, ANIA);
		const b = await put(SRAM, "bob's", "none", "sol-b", undefined, BOB);
		expect([a.status, b.status]).toEqual([200, 200]);
		await a.text();
		await b.text();
		expect(await manifest("ania")).toEqual([`${await sha("ania's")}\t6\tsol-a\t0\tsnes/Super Mario World/sram`]);
		expect(await manifest("bob")).toEqual([`${await sha("bob's")}\t5\tsol-b\t0\tsnes/Super Mario World/sram`]);
		expect(await manifest("p1")).toEqual([]);
		expect(await (await call(at(SRAM, "ania"))).text()).toBe("ania's");
		expect(await (await call(at(SRAM, "bob"))).text()).toBe("bob's");
		const none = await call(at(SRAM));
		expect(none.status).toBe(404);
		await none.text();
		// One profile's version is not another's, whatever the hash.
		const other = await call(`${at(SRAM, "bob")}?sha256=${await sha("ania's")}`);
		expect(other.status).toBe(404);
		await other.text();
	});

	it("does not let one profile's save conflict with another's", async () => {
		await (await put(SRAM, "v1", "none", "sol-a", undefined, ANIA)).text();
		// Bob has never uploaded this path: his base is none, and Ania's version is not his.
		const first = await put(SRAM, "bob v1", "none", "sol-b", undefined, BOB);
		expect(first.status).toBe(200);
		await first.text();
		// Each replaces its own over its own base, and a stale base conflicts with its own profile's only.
		const second = await put(SRAM, "ania v2", await sha("v1"), "sol-a", undefined, ANIA);
		expect(second.status).toBe(200);
		await second.text();
		const stale = await put(SRAM, "bob v2", await sha("v1"), "sol-b", undefined, BOB);
		expect(stale.status).toBe(409);
		expect(await stale.text()).toBe(`${await sha("bob v1")}\t6\tsol-b\t0\tsnes/Super Mario World/sram\n`);
		// A deletion of one profile's save leaves the other's.
		expect((await del(SRAM, await sha("ania v2"), "sol-a", "ania")).status).toBe(200);
		expect(await manifest("ania")).toEqual(["-\t0\tsol-a\t0\tsnes/Super Mario World/sram"]);
		expect(await manifest("bob")).toEqual([`${await sha("bob v1")}\t6\tsol-b\t0\tsnes/Super Mario World/sram`]);
		expect(await (await call(at(SRAM, "bob"))).text()).toBe("bob v1");
	});

	it("lets two profiles create the same path at once, each its own", async () => {
		const replies = await Promise.all([
			put(SRAM, "from a", "none", "sol-a", undefined, ANIA), put(SRAM, "from b", "none", "sol-b", undefined, BOB),
		]);
		expect(replies.map((r) => r.status)).toEqual([200, 200]);
		await Promise.all(replies.map((r) => r.text()));
		expect(await dataObjects("ania")).toHaveLength(1);
		expect(await dataObjects("bob")).toHaveLength(1);
	});

	it("keeps a profile's objects under its key, and a key does not reach into a longer one", async () => {
		await (await put(SRAM, "x", "none", "sol-a", undefined, { user: "ania" })).text();
		await (await put(SRAM, "y", "none", "sol-a", undefined, { user: "ania-2" })).text();
		const heads = (await env.SAVES.list({ prefix: "head/" })).objects.map((o) => o.key);
		expect(heads).toEqual(["head/ania-2/snes/Super Mario World/sram", "head/ania/snes/Super Mario World/sram"]);
		expect(await manifest("ania")).toHaveLength(1);
		expect(await manifest("ania-2")).toHaveLength(1);
		expect((await dataObjects("ania"))[0].key).toMatch(/^data\/ania\/snes\/Super Mario World\/sram\/[0-9a-f]{64}\/[0-9a-f-]{36}$/);
	});

	it("lists a profile's saves, deleted ones too, and nothing that is not a save", async () => {
		await (await put("snes/A/sram", "a", "none")).text();
		await (await put("gba/B/state-1", "b", "none")).text();
		await (await del("gba/B/state-1", await sha("b"))).text();
		// Not a save of the profile: too short or too long a name under its key (what API v1 left in a bucket).
		const meta = { customMetadata: { sha256: await sha("old"), size: "3", by: "sol-a", history: await sha("old"), objects: "o", times: "0" } };
		await env.SAVES.put("head/p1/Game/sram", "x", meta);
		await env.SAVES.put("head/p1/a/b/c/d", "x", meta);
		await env.SAVES.put("head/ps1/Game/sram", "x", meta);
		expect(await manifest()).toEqual([
			`-\t0\tsol-a\t0\tgba/B/state-1`,
			`${await sha("a")}\t1\tsol-a\t0\tsnes/A/sram`,
		]);
		expect(await manifest("ps1")).toEqual([]);
	});

	it("follows the cursor of a list past 1000 objects", async () => {
		const meta = { customMetadata: { sha256: await sha("x"), size: "1", by: "sol-a", history: await sha("x"), objects: "o", times: "7" } };
		for (let from = 0; from < 1205; from += 100) {
			await Promise.all(Array.from({ length: Math.min(100, 1205 - from) }, (_, i) => {
				const n = String(from + i).padStart(4, "0");
				return env.SAVES.put(`head/many/snes/G${n}/sram`, "x", meta);
			}));
		}
		await env.SAVES.put("head/many-more/snes/G/sram", "x", meta);
		// R2 gives at most 1000 at a time: the list below is the second call's too.
		expect((await env.SAVES.list({ prefix: "head/many/" })).truncated).toBe(true);
		const lines = await manifest("many");
		expect(lines).toHaveLength(1205);
		expect(new Set(lines).size).toBe(1205);
		expect(lines[0]).toBe(`${await sha("x")}\t1\tsol-a\t7\tsnes/G0000/sram`);
	});
});

describe("time of a save", () => {
	const WHEN = "1714953600";

	it("goes in with the save, and comes back with it and in the list", async () => {
		const r = await put(SRAM, "save one", "none", "sol-a", undefined, { mtime: WHEN });
		expect(r.status).toBe(200);
		const h = await sha("save one");
		const row = `${h}\t8\tsol-a\t${WHEN}\tsnes/Super Mario World/sram`;
		expect(await r.text()).toBe(row + "\n");
		expect(await manifest()).toEqual([row]);
		const got = await call(at(SRAM));
		expect(got.headers.get("x-sol-mtime")).toBe(WHEN);
		expect(await got.text()).toBe("save one");
		// The 409 shows the cloud's time as well.
		const lost = await put(SRAM, "other", "none", "sol-b", undefined, { mtime: "1714953700" });
		expect(lost.status).toBe(409);
		expect(await lost.text()).toBe(row + "\n");
	});

	it("is 0 when the console could not tell", async () => {
		for (const [n, mtime] of [[0, undefined], [1, "0"], [2, "00"]] as const) {
			const path = `snes/G${n}/sram`;
			const r = await put(path, "x", "none", "sol-a", undefined, { mtime });
			expect(r.status).toBe(200);
			await r.text();
			const got = await call(at(path));
			expect(got.headers.get("x-sol-mtime")).toBe("0");
			await got.text();
		}
		expect((await manifest()).every((l) => l.split("\t")[3] === "0")).toBe(true);
	});

	it("refuses a time that is not a number, and stores nothing", async () => {
		for (const mtime of ["", " ", "abc", "-1", "+5", "1.5", "1e9", "0x10", "1".repeat(13), "NaN"]) {
			const r = await put(SRAM, "x", "none", "sol-a", undefined, { mtime });
			expect(r.status, JSON.stringify(mtime)).toBe(400);
			expect(await r.text()).toContain("X-Sol-Mtime");
		}
		expect(await manifest()).toEqual([]);
		expect((await env.SAVES.list({ prefix: "data/" })).objects).toHaveLength(0);
	});

	it("is kept for each version the cloud still has", async () => {
		await (await put(SRAM, "v1", "none", "sol-a", undefined, { mtime: "1700000001" })).text();
		await (await put(SRAM, "v2", await sha("v1"), "sol-a", undefined, { mtime: "1700000002" })).text();
		const current = await call(at(SRAM));
		expect(current.headers.get("x-sol-mtime")).toBe("1700000002");
		await current.text();
		const older = await call(`${at(SRAM)}?sha256=${await sha("v1")}`);
		expect(older.headers.get("x-sol-mtime")).toBe("1700000001");
		expect(await older.text()).toBe("v1");
		// The older bytes written again are a new version with a new time.
		await (await put(SRAM, "v1", await sha("v2"), "sol-b", undefined, { mtime: "1700000009" })).text();
		expect((await manifest())[0].split("\t")[3]).toBe("1700000009");
	});

	it("stays as it was when the same bytes are sent again", async () => {
		await (await put(SRAM, "same", "none", "sol-a", undefined, { mtime: "1700000001" })).text();
		const again = await put(SRAM, "same", "none", "sol-b", undefined, { mtime: "1700000999" });
		expect(again.status).toBe(200);
		expect((await again.text()).split("\t")[3]).toBe("1700000001");
		expect((await manifest())[0].split("\t")[3]).toBe("1700000001");
	});

	it("is 0 for a deleted save, and its older versions keep theirs", async () => {
		await (await put(SRAM, "v1", "none", "sol-a", undefined, { mtime: WHEN })).text();
		await (await del(SRAM, await sha("v1"))).text();
		expect(await manifest()).toEqual(["-\t0\tsol-a\t0\tsnes/Super Mario World/sram"]);
		const old = await call(`${at(SRAM)}?sha256=${await sha("v1")}`);
		expect(old.headers.get("x-sol-mtime")).toBe(WHEN);
		await old.text();
	});
});

describe("backups", () => {
	async function backup(body: string, hash?: string): Promise<Response> {
		const headers = { "x-sol-console": "sol-a", "x-sol-sha256": hash ?? (await sha(body)) };
		return call("/v2/backups", { method: "PUT", body, headers });
	}

	it("keeps different uploads in the same millisecond separate", async () => {
		vi.useFakeTimers({ toFake: ["Date"] });
		vi.setSystemTime(new Date("2026-11-08T12:00:00.000Z"));
		try {
			const a = await backup("first backup");
			const nameA = (await a.text()).trim();
			const invalid = await backup("invalid backup", "0".repeat(64));
			expect(invalid.status).toBe(400);
			await invalid.text();
			const b = await backup("second backup");
			const nameB = (await b.text()).trim();
			expect(nameA).not.toBe(nameB);
			const first = await call(`/v2/backups/${nameA}`);
			expect(await first.text()).toBe("first backup");
			const second = await call(`/v2/backups/${nameB}`);
			expect(await second.text()).toBe("second backup");
		} finally {
			vi.useRealTimers();
		}
	});

	it("rejects short and long streamed bodies without leaving a backup", async () => {
		for (const length of [3, 5]) {
			const body = new ReadableStream<Uint8Array>({
				start(controller) {
					controller.enqueue(new TextEncoder().encode("four"));
					controller.close();
				},
			});
			const r = await worker.fetch(new Request(`${ORIGIN}/v2/backups`, {
				method: "PUT", body,
				headers: { ...AUTH, "content-length": String(length), "x-sol-console": "sol-a", "x-sol-sha256": await sha("four") },
			}), env);
			expect(r.status).toBe(400);
			await r.text();
			expect((await env.SAVES.list({ prefix: "backups/" })).objects).toHaveLength(0);
		}
	});

	it("still reads timestamp-only backup names", async () => {
		const name = "sol-a/2026-10-30T12-00-00-000Z.tar";
		await env.SAVES.put(`backups/${name}`, "legacy backup", { customMetadata: { sha256: await sha("legacy backup"), by: "sol-a" } });
		const r = await call(`/v2/backups/${name}`);
		expect(r.status).toBe(200);
		expect(await r.text()).toBe("legacy backup");
	});

	it("stores a backup under the cloud's time, lists it and gives it back", async () => {
		const r = await backup("tar bytes");
		expect(r.status).toBe(201);
		const name = (await r.text()).trim();
		expect(name).toMatch(/^sol-a\/\d{4}-\d\d-\d\dT\d\d-\d\d-\d\d-\d{3}Z-[0-9a-f-]{36}\.tar$/);
		const list = await call("/v2/backups");
		expect(await list.text()).toBe(`${await sha("tar bytes")}\t9\tsol-a\t${name}\n`);
		const got = await call(`/v2/backups/${name}`);
		expect(got.status).toBe(200);
		expect(await got.text()).toBe("tar bytes");
	});

	it("deletes a backup whose bytes do not match its hash", async () => {
		const r = await backup("tar bytes", await sha("other"));
		expect(r.status).toBe(400);
		await r.text();
		const list = await call("/v2/backups");
		expect(await list.text()).toBe("");
	});

	it("keeps BACKUPS_KEPT backups of each console", async () => {
		const names = [];
		for (const body of ["one", "two", "three"]) {
			names.push((await (await backup(body)).text()).trim());
			await new Promise((r) => setTimeout(r, 5));
		}
		const list = (await (await call("/v2/backups")).text()).split("\n").filter(Boolean);
		expect(list.map((l) => l.split("\t")[3])).toEqual(names.slice(1));
	});

	it("refuses names that are not a backup's", async () => {
		for (const name of ["sol-a", "sol-a/../x.tar", "SOL/2026.tar", "sol-a/x.zip"]) {
			const r = await call(`/v2/backups/${name}`);
			expect(r.status, name).toBe(400);
			await r.text();
		}
	});
});

describe("box art packs", () => {
	it("lists the packs and gives one", async () => {
		await env.SAVES.put("packs/nes.pack", "SOL BOXART 1\n");
		await env.SAVES.put("head/nes/x/sram", "");
		const list = await call("/v2/packs");
		expect(list.status).toBe(200);
		expect(await list.text()).toBe("nes.pack 13\n");
		const pack = await call("/v2/packs/nes.pack");
		expect(pack.status).toBe(200);
		expect(pack.headers.get("content-length")).toBe("13");
		expect(await pack.text()).toBe("SOL BOXART 1\n");
	});

	it("answers for no pack, a bad name and no token", async () => {
		expect((await call("/v2/packs/snes.pack")).status).toBe(404);
		expect((await call("/v2/packs/..%2Fhead.pack")).status).toBe(400);
		const bare = new Request(`${ORIGIN}/v2/packs`);
		expect((await exports.default.fetch(bare)).status).toBe(401);
	});
});
