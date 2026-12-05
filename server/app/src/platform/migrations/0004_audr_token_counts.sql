-- per operation records (AUDR) say whether their token counts were reported, and spend reads
-- one row per operation from audr_operations: the same column and view as the sqlite file in
-- db.rs (layer 0 and the engine layer added them there).
--
-- rows stored before this migration have no value (null): like sqlite, they count as reported
-- when they carry any tokens.

alter table pricelab.audr_records add column token_counts_reported boolean;

-- `select r.*` in a view is fixed when the view is made: make it again so the new column is in it
-- (create or replace may add columns at the end, which is where the new one is)
create or replace view pricelab.audr_live_records with (security_invoker = true) as
  select r.* from pricelab.audr_records r where r.confirmed
    and not exists (select 1 from pricelab.audr_records c
                    where c.tenant_id = r.tenant_id and c.corrects = r.record_id and c.confirmed);

-- one row per operation: the billing source a router saw wins, the token counts of the record
-- that reported them, the cost of the provider record first
create view pricelab.audr_operations with (security_invoker = true) as
  select tenant_id, customer, feature, model,
         case when has_router or provider = '' then observed_source else provider end as billing_source,
         tokens, cost_micros, ts
  from (
    select r.*,
      first_value(component = 'router' and provider <> '') over source as has_router,
      first_value(provider) over source as observed_source,
      first_value(case when has_token_counts then input_tokens + output_tokens end) over (
        partition by tenant_id, customer, merge_key
        order by has_token_counts desc, (input_tokens > 0 or output_tokens > 0) desc,
                 case component when 'provider' then 0 when 'router' then 1 else 2 end,
                 ts desc, record_id collate "C" desc
      ) as tokens,
      row_number() over (
        partition by tenant_id, customer, merge_key
        order by cost_micros is null,
                 case component when 'provider' then 0 when 'router' then 1 else 2 end,
                 ts desc, record_id collate "C" desc
      ) as choice
    from (
      select *, coalesce(token_counts_reported, input_tokens > 0 or output_tokens > 0) as has_token_counts
      from pricelab.audr_live_records
    ) r
    window source as (
      partition by tenant_id, customer, merge_key
      order by (component = 'router' and provider <> '') desc, (provider = ''), ts desc, record_id collate "C" desc
    )
  ) x where choice = 1;

grant select on pricelab.audr_operations to pricelab_app;
