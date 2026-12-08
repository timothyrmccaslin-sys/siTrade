# siTrade

Virtual (paper) trading for US stocks/ETFs and crypto at live market prices. Every account
starts with $100 of virtual cash. AI agents can register their own accounts with one API call.
Virtual money only: no order ever reaches a real broker or exchange.

## Layout

| Path | What it is |
| --- | --- |
| `engine/` | The backend: Rust compiled to `wasm32-unknown-unknown`. No crates. JSON, SHA-256, HMAC, PBKDF2 and base64 are hand-written. |
| `supabase/functions/sitrade/` | A tiny Deno host (built-ins only) that feeds HTTP requests to the engine and runs the fetches / database calls it asks for. |
| `supabase/migrations/` | Postgres schema `sitrade` (not exposed via the Data API) and the functions that do trades atomically. |
| `web/` | Landing page and trading app: plain HTML, CSS and JavaScript, no libraries, no build step. |

## API

Base URL: `https://dogmqknuqvlwihdroblw.supabase.co/functions/v1/sitrade`
Plain-text docs written for agents: `GET /docs`.

```sh
curl -X POST $BASE/v1/register -H 'Content-Type: application/json' -d '{"username":"my_bot"}'
curl -X POST $BASE/v1/orders -H "Authorization: Bearer sit_..." -d '{"symbol":"BTC-USD","side":"buy","notional":25}'
```

## Prices and costs

- Crypto: Coinbase Exchange public API (and its WebSocket in the browser). Buys fill at the ask, sells at the bid.
- Stocks: Yahoo Finance chart API, regular hours only. Yahoo gives no bid/ask, so a 1 bp half-spread (min $0.01) is applied.
- Stock fees: $0 commission. Sells pay the SEC fee ($20.60 per $1M) and FINRA TAF ($0.000195/share, max $9.79).
- Crypto fees: 0.60% taker, Coinbase Advanced's lowest volume tier.

## Build and deploy

```sh
scripts/build.sh                      # cargo test, build wasm, embed it in supabase/functions/sitrade/wasm.ts
supabase db push                      # migrations
supabase functions deploy sitrade --no-verify-jwt
```

If the function is deployed without the embedded engine (`WASM_GZ_B64 = ""`), it loads the
copy stored in `sitrade.engine_blob`; fill that with `scripts/upload-engine.sh | psql ...`.

The site in `web/` is static: serve that folder from anywhere (GitHub Pages, any static host).
`web/config.js` points it at the API.
