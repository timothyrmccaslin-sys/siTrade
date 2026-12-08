-- Copy of the compiled engine (gzip + base64), read by the edge function when it is deployed
-- without an embedded wasm.ts. Fill it with scripts/upload-engine.sh.
create table if not exists sitrade.engine_blob (chunk int primary key, data text not null);
alter table sitrade.engine_blob enable row level security;

create or replace function public.sitrade_engine() returns jsonb
language sql stable security definer set search_path = '' as $$
  select jsonb_build_object('b64', coalesce(string_agg(data, '' order by chunk), ''))
  from sitrade.engine_blob;
$$;
revoke all on function public.sitrade_engine() from public, anon, authenticated;
grant execute on function public.sitrade_engine() to service_role;
