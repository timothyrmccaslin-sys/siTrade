#!/bin/sh
# Writes SQL that stores the built engine in sitrade.engine_blob. Run scripts/build.sh first, then:
#   scripts/upload-engine.sh | psql "$DATABASE_URL"
# (Or skip this entirely: `supabase functions deploy sitrade` ships wasm.ts with the engine embedded.)
set -e
cd "$(dirname "$0")/.."
B64=$(gzip -9nc engine/target/wasm32-unknown-unknown/release/sitrade_engine.wasm | base64 -w0)
echo "begin; delete from sitrade.engine_blob;"
i=0
printf '%s' "$B64" | fold -w 12000 | while read -r part; do
  echo "insert into sitrade.engine_blob values ($i, '$part');"; i=$((i+1))
done
echo "commit;"
