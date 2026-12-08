-- Lets an account delete itself (DELETE /v1/account). api_keys, positions and trades cascade.
create or replace function public.sitrade_delete_account(p_account uuid)
returns jsonb language sql security definer set search_path = '' as $$
  with d as (delete from sitrade.accounts where id = p_account returning username)
  select to_jsonb(username) from d;
$$;
revoke all on function public.sitrade_delete_account(uuid) from public, anon, authenticated;
grant execute on function public.sitrade_delete_account(uuid) to service_role;
