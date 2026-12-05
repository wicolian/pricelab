-- pricelab on postgres: every tenant table has tenant_id, forced row level security
-- and one policy on current_setting('app.tenant_id'). forward only: never edit a
-- migration that has run; add a new one.
--
-- run as the owner role (ci, or the owner by hand). the server runs as
-- pricelab_app: not the owner, no bypassrls, so the policies always apply.
-- current_setting(..., true) is null when unset, so a connection with no tenant reads 0 rows.

do $$
begin
  if not exists (select 1 from pg_roles where rolname = 'pricelab_app') then
    create role pricelab_app nologin nobypassrls;
  end if;
end
$$;

-- the owner may act as the app role (the server does `set role pricelab_app` on connect)
do $$
begin
  -- postgres 16+: the creator of a role has admin on it but may not set role to it until granted
  if not exists (select 1 from pg_auth_members m
                 where m.roleid = 'pricelab_app'::regrole and m.member = current_user::regrole and m.set_option) then
    execute 'grant pricelab_app to ' || quote_ident(current_user) || ' with set true, inherit false';
  end if;
end
$$;

create schema if not exists pricelab;
revoke all on schema pricelab from public;
grant usage on schema pricelab to pricelab_app;

-- the audit log: append only. hash chain per tenant (see platform/audit.rs)
create table pricelab.audit_log (
  id text primary key,
  tenant_id text not null,
  seq bigint not null,
  at bigint not null,
  actor_type text not null,
  actor_id text not null,
  actor_role text not null,
  action text not null,
  target_type text not null,
  target_id text not null,
  detail text not null,
  prev_hash text not null,
  hash text not null,
  unique (tenant_id, seq)
);
create function pricelab.audit_log_append_only() returns trigger language plpgsql as $$
begin
  raise exception 'audit log is append only';
end
$$;
create trigger audit_log_no_change before update or delete on pricelab.audit_log
  for each row execute function pricelab.audit_log_append_only();
create trigger audit_log_no_truncate before truncate on pricelab.audit_log
  for each statement execute function pricelab.audit_log_append_only();

-- feature flags. tenant_id '*' is the global value, readable by every tenant
create table pricelab.feature_flags (
  tenant_id text not null,
  flag text not null,
  enabled boolean not null,
  updated_at bigint not null,
  updated_by text not null,
  primary key (tenant_id, flag)
);

-- members and their role. the browser session of a workspace is its owner (kind 'session')
create table pricelab.members (
  id text primary key,
  tenant_id text not null,
  kind text not null check (kind in ('session', 'member')),
  role text not null check (role in ('owner', 'admin', 'finance', 'developer', 'viewer')),
  name text not null,
  token_prefix text,
  created_at bigint not null,
  created_by text not null,
  revoked_at bigint
);
create index members_tenant on pricelab.members (tenant_id);

-- per-workspace data key, wrapped by the master key (envelope encryption)
create table pricelab.tenant_keys (
  tenant_id text primary key,
  kek_id text not null,
  wrapped_dek text not null,
  created_at bigint not null
);

-- secrets sealed under the tenant's data key, associated data tenant|kind
create table pricelab.tenant_secrets (
  tenant_id text not null,
  kind text not null,
  sealed text not null,
  updated_at bigint not null,
  primary key (tenant_id, kind)
);

-- workspace data: what accounts.db and the workspace sqlite files hold today
create table pricelab.kv (
  tenant_id text not null,
  key text not null,
  value text not null,
  updated bigint not null,
  primary key (tenant_id, key)
);

create table pricelab.cost_events (
  tenant_id text not null,
  id text not null,
  customer text not null,
  feature text not null,
  model text not null,
  input_tokens bigint not null default 0,
  output_tokens bigint not null default 0,
  cost_micros bigint not null,
  ts bigint not null,
  primary key (tenant_id, id)
);
create index cost_events_cust_ts on pricelab.cost_events (tenant_id, customer, ts);

create table pricelab.audr_records (
  tenant_id text not null,
  record_id text not null,
  corrects text,
  component text not null,
  merge_key text not null,
  run_id text not null,
  outcome text,
  customer text not null,
  feature text not null,
  model text not null,
  provider text not null,
  input_tokens bigint not null,
  output_tokens bigint not null,
  cost_micros bigint,
  ts bigint not null,
  confirmed boolean not null,
  primary key (tenant_id, record_id)
);
create index audr_records_key on pricelab.audr_records (tenant_id, customer, merge_key);
create index audr_records_corrects on pricelab.audr_records (tenant_id, corrects);
create index audr_records_run on pricelab.audr_records (tenant_id, customer, run_id);

-- the same views as the sqlite file. security_invoker: the caller's row level security applies
create view pricelab.audr_live_records with (security_invoker = true) as
  select r.* from pricelab.audr_records r where r.confirmed
    and not exists (select 1 from pricelab.audr_records c
                    where c.tenant_id = r.tenant_id and c.corrects = r.record_id and c.confirmed);

create view pricelab.audr_cost_events with (security_invoker = true) as
  select tenant_id, 'src:audr:' || length(customer) || ':' || customer || ':' || merge_key as id,
         customer, feature, model, provider, input_tokens, output_tokens, cost_micros, ts
  from (
    select r.*, row_number() over (
      partition by tenant_id, customer, merge_key
      order by case component when 'provider' then 0 when 'router' then 1 else 2 end, ts desc, record_id desc
    ) as choice
    from pricelab.audr_live_records r where cost_micros is not null
  ) x where choice = 1 and (cost_micros > 0 or input_tokens > 0 or output_tokens > 0);

-- routing tables: a hash or an id to a tenant, nothing else. no tenant data, so no
-- row level security; they let a request find its tenant before it can set app.tenant_id
create table pricelab.member_tokens (
  token_hash text primary key,
  member_id text not null unique,
  tenant_id text not null
);
create table pricelab.deletion_queue (
  tenant_id text primary key,
  requested_at bigint not null,
  purge_after bigint not null,
  cancelled_at bigint,
  purged_at bigint
);

-- row level security on every tenant table
do $$
declare t text;
begin
  foreach t in array array['audit_log', 'members', 'tenant_keys', 'tenant_secrets', 'kv', 'cost_events', 'audr_records'] loop
    execute format('alter table pricelab.%I enable row level security', t);
    execute format('alter table pricelab.%I force row level security', t);
    execute format($p$create policy tenant_isolation on pricelab.%I
      using (tenant_id = current_setting('app.tenant_id', true))
      with check (tenant_id = current_setting('app.tenant_id', true))$p$, t);
  end loop;
end
$$;

-- flags: a tenant reads its own and the global ('*') values, and writes only under its own tenant id
-- (a global change runs with app.tenant_id = '*')
alter table pricelab.feature_flags enable row level security;
alter table pricelab.feature_flags force row level security;
create policy flags_read on pricelab.feature_flags for select
  using (tenant_id = current_setting('app.tenant_id', true) or tenant_id = '*');
create policy flags_write on pricelab.feature_flags for insert
  with check (tenant_id = current_setting('app.tenant_id', true));
create policy flags_update on pricelab.feature_flags for update
  using (tenant_id = current_setting('app.tenant_id', true))
  with check (tenant_id = current_setting('app.tenant_id', true));
create policy flags_delete on pricelab.feature_flags for delete
  using (tenant_id = current_setting('app.tenant_id', true));

-- what the app role may do: read and write tenant rows, only add audit rows, no ddl
grant select, insert, update, delete on pricelab.feature_flags, pricelab.members, pricelab.tenant_keys,
  pricelab.tenant_secrets, pricelab.kv, pricelab.cost_events, pricelab.audr_records,
  pricelab.member_tokens, pricelab.deletion_queue to pricelab_app;
grant select, insert on pricelab.audit_log to pricelab_app;
grant select on pricelab.audr_live_records, pricelab.audr_cost_events to pricelab_app;
