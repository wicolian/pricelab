-- api keys are bound to the Stripe account their workspace ran on when the key was made, and
-- remember whether they were made with no login on a server with no ingest token (minted_open):
-- such a key stops once an ingest token is set. same columns as the sqlite table in keys.rs.
--
-- keys are found by their public prefix (first 12 characters) and told apart with a
-- constant-time HMAC compare, so the routing table carries the prefix too.
--
-- rows made before this migration have no account and an empty route prefix: they are not
-- found and their owners make new keys (fail closed, as on sqlite).

alter table pricelab.api_keys add column account text not null default '';
alter table pricelab.api_keys add column minted_open boolean not null default false;
create index api_keys_tenant_prefix on pricelab.api_keys(tenant_id, prefix);

alter table pricelab.api_key_routes add column prefix text not null default '';
create index api_key_routes_prefix on pricelab.api_key_routes(prefix);
