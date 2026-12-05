-- workspace api keys on postgres. the key row is tenant data (row level security);
-- the route table maps a key hash to its tenant so a request can find its tenant
-- before it can set app.tenant_id. it holds the hash and the tenant id only.

create table pricelab.api_keys (
  tenant_id text not null,
  id text not null,
  org_id text not null,
  name text not null,
  prefix text not null,
  hash text not null,
  environment text not null,
  scopes text not null,
  created_at bigint not null,
  last_used_at bigint,
  revoked_at bigint,
  primary key (tenant_id, id),
  unique (hash)
);
alter table pricelab.api_keys enable row level security;
alter table pricelab.api_keys force row level security;
create policy tenant_isolation on pricelab.api_keys
  using (tenant_id = current_setting('app.tenant_id', true))
  with check (tenant_id = current_setting('app.tenant_id', true));

create table pricelab.api_key_routes (
  hash text primary key,
  tenant_id text not null
);

grant select, insert, update, delete on pricelab.api_keys, pricelab.api_key_routes to pricelab_app;
