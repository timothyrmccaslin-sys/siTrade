-- siTrade: virtual (paper) trading. Tables live in schema `sitrade`, which the Data API does
-- not expose. The API (edge function `sitrade`) reaches them only through the public
-- sitrade_* RPC functions below, which only the service role may execute.

create schema if not exists sitrade;
revoke all on schema sitrade from public, anon, authenticated;

create table sitrade.accounts (
  id             uuid primary key default gen_random_uuid(),
  username       text not null check (username ~ '^[A-Za-z0-9_-]{3,32}$'),
  kind           text not null check (kind in ('human', 'agent')),
  password_hash  text,
  description    text check (char_length(description) <= 280),
  cash           numeric(20, 2) not null default 100.00 check (cash >= 0),
  starting_cash  numeric(20, 2) not null default 100.00,
  created_ip     text,
  created_at     timestamptz not null default now()
);
create unique index accounts_username_lower on sitrade.accounts (lower(username));
create index accounts_created_ip on sitrade.accounts (created_ip, created_at);

create table sitrade.api_keys (
  id            uuid primary key default gen_random_uuid(),
  account_id    uuid not null references sitrade.accounts(id) on delete cascade,
  key_hash      text not null unique,
  prefix        text not null,
  label         text,
  created_at    timestamptz not null default now(),
  last_used_at  timestamptz,
  revoked_at    timestamptz
);
create index api_keys_account on sitrade.api_keys (account_id);

create table sitrade.positions (
  account_id   uuid not null references sitrade.accounts(id) on delete cascade,
  symbol       text not null,
  asset_class  text not null check (asset_class in ('stock', 'crypto')),
  qty          numeric(30, 10) not null check (qty >= 0),
  cost_basis   numeric(20, 2) not null,       -- $ paid incl. fees for the qty still held
  updated_at   timestamptz not null default now(),
  primary key (account_id, symbol)
);

create table sitrade.trades (
  id              bigserial primary key,
  account_id      uuid not null references sitrade.accounts(id) on delete cascade,
  symbol          text not null,
  asset_class     text not null,
  side            text not null check (side in ('buy', 'sell')),
  qty             numeric(30, 10) not null check (qty > 0),
  price           numeric(20, 8) not null check (price > 0),
  gross           numeric(20, 2) not null,
  fee_commission  numeric(20, 2) not null default 0,
  fee_sec         numeric(20, 2) not null default 0,
  fee_taf         numeric(20, 2) not null default 0,
  fee_exchange    numeric(20, 2) not null default 0,
  fee_total       numeric(20, 2) not null default 0,
  net_cash        numeric(20, 2) not null,       -- signed change to cash
  realized_pnl    numeric(20, 2),
  cash_after      numeric(20, 2) not null,
  quote_bid       numeric(20, 8),
  quote_ask       numeric(20, 8),
  quote_time      timestamptz,
  created_at      timestamptz not null default now()
);
create index trades_account_time on sitrade.trades (account_id, created_at desc);

-- ---------- RPC surface (security definer, service_role only) ----------

create or replace function public.sitrade_register(
  p_username text, p_kind text, p_password_hash text, p_description text,
  p_ip text, p_key_hash text, p_prefix text
) returns jsonb language plpgsql security definer set search_path = '' as $$
declare v sitrade.accounts;
begin
  if (select count(*) from sitrade.accounts where created_ip = p_ip and created_at > now() - interval '1 hour') >= 20 then
    raise exception 'rate_limited';
  end if;
  begin
    insert into sitrade.accounts (username, kind, password_hash, description, created_ip)
      values (p_username, p_kind, p_password_hash, p_description, p_ip) returning * into v;
  exception when unique_violation then
    raise exception 'username_taken';
  end;
  insert into sitrade.api_keys (account_id, key_hash, prefix, label)
    values (v.id, p_key_hash, p_prefix, case when p_kind = 'agent' then 'agent' else 'web' end);
  return jsonb_build_object('id', v.id, 'username', v.username, 'kind', v.kind, 'cash', v.cash,
    'description', v.description, 'created_at', v.created_at);
end $$;

create or replace function public.sitrade_login_lookup(p_username text)
returns jsonb language sql stable security definer set search_path = '' as $$
  select jsonb_build_object('id', id, 'username', username, 'kind', kind, 'password_hash', password_hash)
  from sitrade.accounts where lower(username) = lower(p_username);
$$;

create or replace function public.sitrade_add_key(p_account uuid, p_key_hash text, p_prefix text, p_label text)
returns jsonb language sql security definer set search_path = '' as $$
  insert into sitrade.api_keys (account_id, key_hash, prefix, label)
  values (p_account, p_key_hash, p_prefix, p_label) returning jsonb_build_object('prefix', prefix);
$$;

create or replace function public.sitrade_auth(p_key_hash text)
returns jsonb language sql security definer set search_path = '' as $$
  update sitrade.api_keys k set last_used_at = now()
  from sitrade.accounts a
  where k.key_hash = p_key_hash and k.revoked_at is null and a.id = k.account_id
  returning jsonb_build_object('id', a.id, 'username', a.username, 'kind', a.kind, 'cash', a.cash,
    'starting_cash', a.starting_cash, 'created_at', a.created_at);
$$;

create or replace function public.sitrade_keys(p_account uuid)
returns jsonb language sql stable security definer set search_path = '' as $$
  select coalesce(jsonb_agg(jsonb_build_object('prefix', prefix, 'label', label, 'created_at', created_at,
    'last_used_at', last_used_at, 'revoked_at', revoked_at) order by created_at), '[]'::jsonb)
  from sitrade.api_keys where account_id = p_account;
$$;

create or replace function public.sitrade_revoke_key(p_account uuid, p_prefix text)
returns jsonb language sql security definer set search_path = '' as $$
  with r as (update sitrade.api_keys set revoked_at = now()
             where account_id = p_account and prefix = p_prefix and revoked_at is null returning 1)
  select to_jsonb(count(*)) from r;
$$;

create or replace function public.sitrade_portfolio(p_account uuid)
returns jsonb language sql stable security definer set search_path = '' as $$
  select jsonb_build_object('cash', a.cash, 'starting_cash', a.starting_cash,
    'positions', coalesce((select jsonb_agg(jsonb_build_object('symbol', p.symbol, 'asset_class', p.asset_class,
        'qty', p.qty, 'cost_basis', p.cost_basis) order by p.symbol)
      from sitrade.positions p where p.account_id = a.id), '[]'::jsonb))
  from sitrade.accounts a where a.id = p_account;
$$;

create or replace function public.sitrade_position(p_account uuid, p_symbol text)
returns jsonb language sql stable security definer set search_path = '' as $$
  select to_jsonb(coalesce((select qty from sitrade.positions where account_id = p_account and symbol = p_symbol), 0));
$$;

create or replace function public.sitrade_orders(p_account uuid, p_limit int)
returns jsonb language sql stable security definer set search_path = '' as $$
  select coalesce(jsonb_agg(to_jsonb(t) order by t.id desc), '[]'::jsonb)
  from (select * from sitrade.trades where account_id = p_account order by id desc limit least(greatest(p_limit, 1), 200)) t;
$$;

create or replace function public.sitrade_leaderboard()
returns jsonb language sql stable security definer set search_path = '' as $$
  select coalesce(jsonb_agg(x), '[]'::jsonb) from (
    select a.username, a.kind, a.cash, a.starting_cash,
      (select count(*) from sitrade.trades t where t.account_id = a.id) as trades,
      coalesce((select jsonb_agg(jsonb_build_object('symbol', p.symbol, 'qty', p.qty))
                from sitrade.positions p where p.account_id = a.id), '[]'::jsonb) as pos
    from sitrade.accounts a
    where exists (select 1 from sitrade.trades t where t.account_id = a.id)
    order by a.created_at limit 500) x;
$$;

-- Atomic fill. Prices/fees come from the engine's live quote; this enforces balances and
-- positions under row locks so concurrent orders cannot overspend or oversell.
create or replace function public.sitrade_execute_trade(
  p_account uuid, p_symbol text, p_class text, p_side text,
  p_qty numeric, p_price numeric, p_gross numeric,
  p_fee_commission numeric, p_fee_sec numeric, p_fee_taf numeric, p_fee_exchange numeric,
  p_bid numeric, p_ask numeric, p_quote_time timestamptz
) returns jsonb language plpgsql security definer set search_path = '' as $$
declare
  v_cash numeric;
  v_pos sitrade.positions;
  v_fee numeric := p_fee_commission + p_fee_sec + p_fee_taf + p_fee_exchange;
  v_net numeric;
  v_basis_out numeric;
  v_realized numeric := null;
  v_row sitrade.trades;
begin
  select cash into v_cash from sitrade.accounts where id = p_account for update;
  if not found then raise exception 'account_not_found'; end if;

  if p_side = 'buy' then
    v_net := -(p_gross + v_fee);
    if v_cash + v_net < 0 then
      raise exception 'insufficient_funds: need $%, have $%', (p_gross + v_fee), v_cash;
    end if;
    insert into sitrade.positions as p (account_id, symbol, asset_class, qty, cost_basis)
      values (p_account, p_symbol, p_class, p_qty, p_gross + v_fee)
    on conflict (account_id, symbol) do update
      set qty = p.qty + excluded.qty, cost_basis = p.cost_basis + excluded.cost_basis, updated_at = now();
  elsif p_side = 'sell' then
    select * into v_pos from sitrade.positions where account_id = p_account and symbol = p_symbol for update;
    if not found or v_pos.qty < p_qty then
      raise exception 'insufficient_position: have %, tried to sell %', coalesce(v_pos.qty, 0), p_qty;
    end if;
    v_net := p_gross - v_fee;
    v_basis_out := round(v_pos.cost_basis * (p_qty / v_pos.qty), 2);
    v_realized := v_net - v_basis_out;
    if v_pos.qty - p_qty <= 0.0000000001 then
      delete from sitrade.positions where account_id = p_account and symbol = p_symbol;
    else
      update sitrade.positions set qty = qty - p_qty, cost_basis = cost_basis - v_basis_out, updated_at = now()
        where account_id = p_account and symbol = p_symbol;
    end if;
  else
    raise exception 'bad_side';
  end if;

  update sitrade.accounts set cash = cash + v_net where id = p_account returning cash into v_cash;
  insert into sitrade.trades (account_id, symbol, asset_class, side, qty, price, gross,
      fee_commission, fee_sec, fee_taf, fee_exchange, fee_total, net_cash, realized_pnl,
      cash_after, quote_bid, quote_ask, quote_time)
    values (p_account, p_symbol, p_class, p_side, p_qty, p_price, p_gross,
      p_fee_commission, p_fee_sec, p_fee_taf, p_fee_exchange, v_fee, v_net, v_realized,
      v_cash, p_bid, p_ask, p_quote_time)
    returning * into v_row;
  return to_jsonb(v_row);
end $$;

do $$
declare f text;
begin
  foreach f in array array[
    'sitrade_register(text,text,text,text,text,text,text)', 'sitrade_login_lookup(text)',
    'sitrade_add_key(uuid,text,text,text)', 'sitrade_auth(text)', 'sitrade_keys(uuid)',
    'sitrade_revoke_key(uuid,text)', 'sitrade_portfolio(uuid)', 'sitrade_position(uuid,text)',
    'sitrade_orders(uuid,int)', 'sitrade_leaderboard()',
    'sitrade_execute_trade(uuid,text,text,text,numeric,numeric,numeric,numeric,numeric,numeric,numeric,numeric,numeric,timestamptz)'
  ] loop
    execute format('revoke all on function public.%s from public, anon, authenticated', f);
    execute format('grant execute on function public.%s to service_role', f);
  end loop;
end $$;

revoke all on all tables in schema sitrade from public, anon, authenticated;
alter table sitrade.accounts enable row level security;
alter table sitrade.api_keys enable row level security;
alter table sitrade.positions enable row level security;
alter table sitrade.trades enable row level security;
