// siTrade host shim. All API logic runs in the Rust engine (engine/, compiled to WebAssembly).
// This file only moves bytes: it feeds each HTTP request to the engine, performs the I/O jobs
// the engine asks for (market-data fetches, Postgres RPC calls) and returns the engine's answer.
// Zero dependencies: Deno built-ins only.
import { WASM_GZ_B64 } from "./wasm.ts";

const SUPABASE_URL = Deno.env.get("SUPABASE_URL") ?? "";
const SERVICE_KEY = Deno.env.get("SUPABASE_SERVICE_ROLE_KEY") ?? "";
const BASE = SUPABASE_URL + "/functions/v1/sitrade";
const CORS = {
  "Access-Control-Allow-Origin": "*",
  "Access-Control-Allow-Headers": "authorization, x-api-key, content-type, apikey, x-client-info",
  "Access-Control-Allow-Methods": "GET, POST, DELETE, OPTIONS",
};

type Exports = {
  memory: WebAssembly.Memory;
  alloc(len: number): number;
  handle(ptr: number, len: number): number;
  resume(id: number, ptr: number, len: number): number;
  out_len(): number;
};

async function loadEngine(): Promise<Exports> {
  // The engine ships embedded in wasm.ts (scripts/build.sh). A deploy without it falls back to
  // the copy stored in the database (sitrade.engine_blob, see scripts/upload-engine.sql).
  let b64 = WASM_GZ_B64;
  if (!b64) b64 = (await (await runIo({ rpc: "sitrade_engine" })).body.match(/"b64"\s*:\s*"([^"]*)"/)?.[1]) ?? "";
  const gz = Uint8Array.from(atob(b64), (c) => c.charCodeAt(0));
  const wasm = await new Response(new Blob([gz]).stream().pipeThrough(new DecompressionStream("gzip"))).arrayBuffer();
  const { instance } = await WebAssembly.instantiate(wasm, {});
  return instance.exports as unknown as Exports;
}
const enginePromise = loadEngine();
const te = new TextEncoder(), td = new TextDecoder();

function call(e: Exports, input: string, id?: number): EngineOut {
  const bytes = te.encode(input);
  const ptr = e.alloc(bytes.length);
  new Uint8Array(e.memory.buffer, ptr, bytes.length).set(bytes); // engine takes ownership
  const out = id === undefined ? e.handle(ptr, bytes.length) : e.resume(id, ptr, bytes.length);
  return JSON.parse(td.decode(new Uint8Array(e.memory.buffer, out, e.out_len())));
}

type Io = { fetch?: string; rpc?: string; args?: unknown };
type EngineOut = { id?: number; io?: Io[]; status?: number; type?: string; body?: string };

async function runIo(io: Io): Promise<{ status: number; body: string }> {
  try {
    const res = io.fetch
      ? await fetch(io.fetch, {
        headers: { "User-Agent": "Mozilla/5.0 (compatible; siTrade/1.0)", Accept: "application/json" },
        signal: AbortSignal.timeout(8000),
      })
      : await fetch(`${SUPABASE_URL}/rest/v1/rpc/${io.rpc}`, {
        method: "POST",
        headers: { apikey: SERVICE_KEY, Authorization: `Bearer ${SERVICE_KEY}`, "Content-Type": "application/json" },
        body: JSON.stringify(io.args ?? {}),
        signal: AbortSignal.timeout(8000),
      });
    return { status: res.status, body: await res.text() };
  } catch {
    return { status: 0, body: "" };
  }
}

Deno.serve(async (req) => {
  if (req.method === "OPTIONS") return new Response(null, { headers: CORS });
  try {
    const e = await enginePromise;
    const url = new URL(req.url);
    const rand = Array.from(crypto.getRandomValues(new Uint8Array(64)), (b) => b.toString(16).padStart(2, "0")).join("");
    const body = req.method === "GET" || req.method === "HEAD" ? "" : (await req.text()).slice(0, 16_384);
    let out = call(e, JSON.stringify({
      method: req.method, path: url.pathname, query: Object.fromEntries(url.searchParams),
      auth: req.headers.get("authorization") ?? req.headers.get("x-api-key") ?? "",
      ip: req.headers.get("x-forwarded-for")?.split(",")[0].trim() ?? "unknown",
      body, now: Date.now(), rand, base: BASE,
    }));
    for (let hops = 0; out.io && hops < 8; hops++) {
      const results = await Promise.all(out.io.map(runIo));
      out = call(e, JSON.stringify(results), out.id);
    }
    return new Response(out.body ?? "", { status: out.status ?? 500, headers: { ...CORS, "Content-Type": out.type ?? "application/json" } });
  } catch (err) {
    console.error(err);
    return new Response('{"error":{"code":"internal","message":"Something went wrong."}}', {
      status: 500, headers: { ...CORS, "Content-Type": "application/json" },
    });
  }
});
