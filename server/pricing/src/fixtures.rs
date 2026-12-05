//! five contract shapes that real b2b pricing uses, with made-up customers. the tests prove
//! each to the cent, and the api and docs use them as examples.
//!
//! 1. an enterprise contract on a derived unit (1 unit = 15,000 api requests), billed monthly
//!    in arrears, 10% off list for the initial term then list, illustrative yearly bands that
//!    are not a minimum, and (1b) custom tiers by the number of end tenants.
//! 2. seat plus overage: a platform fee and seats in advance, 1,000 tasks included per seat,
//!    overage in arrears.
//! 3. volume tiers on api calls.
//! 4. prepaid credits with a one-month rollover and a balance cap.
//! 5. a two-year ramped annual commit with a true-up, and a cheaper rate in year 2.

use crate::contract::{
    Account, Anchor, BandPricing, Bands, Billing, Commit, Contract, Counts, Credits, Override,
    Proration, Tenant, Timing, Window,
};
use crate::money::{Qty, Rate, Rounding};
use crate::price::{Allowance, AllowancePer, Charge, Plan, Price, Tier, TierMode};
use crate::unit::{OverTime, Source, TenantAggregation, UnitDef, UnitRounding, Usage};
use chrono::{NaiveDate, NaiveTime};

/// a calendar day of the fixtures (all valid; an impossible one would read as 1970-01-01)
#[must_use]
pub fn day(y: i32, m: u32, d: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(y, m, d).unwrap_or_default()
}

/// one usage record
#[must_use]
pub fn usage(on: NaiveDate, meter: &str, tenant: &str, quantity: i64) -> Usage {
    Usage {
        day: on,
        time: None,
        meter: meter.into(),
        tenant: tenant.into(),
        quantity,
    }
}

/// one usage record at a time of day (UTC)
#[must_use]
pub fn usage_at(on: NaiveDate, hh: u32, mm: u32, meter: &str, quantity: i64) -> Usage {
    Usage {
        time: NaiveTime::from_hms_opt(hh, mm, 0),
        ..usage(on, meter, "", quantity)
    }
}

fn dollars(s: &str) -> Rate {
    Rate::dollars(s).unwrap_or_default()
}

fn unit(id: &str, name: &str, source: Source, over_time: OverTime) -> UnitDef {
    UnitDef {
        id: id.into(),
        name: name.into(),
        source,
        over_time,
        about: String::new(),
    }
}

fn charge(id: &str, label: &str, unit: Option<&str>, price: Price) -> Charge {
    Charge {
        currency: None,
        id: id.into(),
        label: label.into(),
        unit: unit.map(Into::into),
        price,
        included: None,
        cap: None,
        per_tenant: false,
    }
}

fn billing(fixed_fees: Timing) -> Billing {
    Billing {
        every_months: 1,
        anchor: Anchor::Calendar,
        fixed_fees,
        rounding: Rounding::HalfUp,
        proration: None,
    }
}

fn contract(
    id: &str,
    customer: &str,
    list: Plan,
    start: NaiveDate,
    fixed_fees: Timing,
) -> Contract {
    Contract {
        id: id.into(),
        customer: customer.into(),
        list,
        start,
        end: None,
        initial_term_end: None,
        billing: billing(fixed_fees),
        overrides: vec![],
        commit: None,
        minimum: None,
        credits: None,
        bands: None,
        account: None,
    }
}

/// fixture 1: the anonymised enterprise contract
#[must_use]
pub fn enterprise() -> Contract {
    let mut units = unit(
        "unit",
        "unit",
        Source::Derived {
            meter: "api_requests".into(),
            per: 15_000,
            rounding: UnitRounding::Exact,
            tenants: TenantAggregation::RollUp,
            decimals: 4,
        },
        OverTime::Sum,
    );
    units.about = "about 750 dashboard views".into();
    let list = Plan {
        id: "embedded-analytics-list".into(),
        name: "the embedded analytics list price".into(),
        currency: "usd".into(),
        units: vec![
            units,
            unit(
                "tenants",
                "active tenant",
                Source::ActiveTenants {
                    meter: "api_requests".into(),
                },
                OverTime::Sum,
            ),
        ],
        charges: vec![charge(
            "units",
            "Usage units",
            Some("unit"),
            Price::PerUnit {
                rate: dollars("0.90"),
            },
        )],
    };
    let mut c = contract(
        "fixture-1-enterprise",
        "Fernhill Systems",
        list,
        day(2026, 4, 1),
        Timing::Arrears,
    );
    c.initial_term_end = Some(day(2027, 4, 1));
    c.overrides = vec![Override::Discount {
        charge: Some("units".into()),
        bps: 1_000,
        window: Window {
            from: None,
            until: Some(day(2027, 4, 1)),
            ..Window::default()
        },
    }];
    c.bands = Some(Bands {
        unit: "unit".into(),
        edges: vec![
            Qty::units(500),
            Qty::units(2_000),
            Qty::units(5_000),
            Qty::units(10_000),
        ],
        pricing: BandPricing::Illustrative,
    });
    c.account = Some(Account {
        id: "acct_fernhill".into(),
        name: "Fernhill Systems".into(),
        tenants: (1..=3)
            .map(|i| Tenant {
                id: format!("t{i:02}"),
                name: format!("Tenant {i}"),
            })
            .collect(),
    });
    c
}

/// fixture 1b: the same deal with custom tiers by the number of active end tenants
#[must_use]
pub fn enterprise_tenant_tiers() -> Contract {
    let mut c = enterprise();
    c.id = "fixture-1b-tenant-tiers".into();
    c.overrides = vec![Override::Price {
        charge: "units".into(),
        price: Price::Tiered {
            mode: TierMode::Volume,
            tiers: vec![
                Tier {
                    up_to: Some(Qty::units(25)),
                    rate: dollars("0.81"),
                    flat: 0,
                },
                Tier {
                    up_to: Some(Qty::units(100)),
                    rate: dollars("0.75"),
                    flat: 0,
                },
                Tier {
                    up_to: None,
                    rate: dollars("0.70"),
                    flat: 0,
                },
            ],
            select_by: Some("tenants".into()),
        },
        window: Window::default(),
    }];
    c
}

/// fixture 2: seat plus overage
#[must_use]
pub fn seat_overage() -> Contract {
    let mut tasks = charge(
        "tasks",
        "AI tasks",
        Some("task"),
        Price::PerUnit {
            rate: dollars("0.02"),
        },
    );
    tasks.included = Some(Allowance {
        units: Qty::units(1_000),
        per: AllowancePer::Period,
        times: Some("seat".into()),
    });
    let list = Plan {
        id: "team".into(),
        name: "Team".into(),
        currency: "usd".into(),
        units: vec![
            unit(
                "seat",
                "seat",
                Source::Seats {
                    meter: "seats".into(),
                },
                OverTime::Last,
            ),
            unit(
                "task",
                "task",
                Source::Meter {
                    meter: "tasks".into(),
                },
                OverTime::Sum,
            ),
        ],
        charges: vec![
            charge(
                "platform",
                "Platform fee",
                None,
                Price::Flat { amount: 50_000 },
            ),
            charge(
                "seats",
                "Seats",
                Some("seat"),
                Price::PerUnit {
                    rate: dollars("40"),
                },
            ),
            tasks,
        ],
    };
    contract(
        "fixture-2-seat-overage",
        "Quillmark Studio",
        list,
        day(2026, 1, 15),
        Timing::Advance,
    )
}

/// fixture 3: volume tiers on api calls
#[must_use]
pub fn volume_tiers() -> Contract {
    let list = Plan {
        id: "api".into(),
        name: "API".into(),
        currency: "usd".into(),
        units: vec![unit(
            "call",
            "call",
            Source::Meter {
                meter: "calls".into(),
            },
            OverTime::Sum,
        )],
        charges: vec![charge(
            "api",
            "API calls",
            Some("call"),
            Price::Tiered {
                mode: TierMode::Volume,
                tiers: vec![
                    Tier {
                        up_to: Some(Qty::units(10_000)),
                        rate: dollars("0.010"),
                        flat: 0,
                    },
                    Tier {
                        up_to: Some(Qty::units(100_000)),
                        rate: dollars("0.008"),
                        flat: 0,
                    },
                    Tier {
                        up_to: None,
                        rate: dollars("0.006"),
                        flat: 0,
                    },
                ],
                select_by: None,
            },
        )],
    };
    contract(
        "fixture-3-volume",
        "Lumen Parcel",
        list,
        day(2026, 1, 1),
        Timing::Arrears,
    )
}

/// fixture 4: prepaid credits with rollover
#[must_use]
pub fn prepaid_credits() -> Contract {
    let list = Plan {
        id: "credits".into(),
        name: "Credits".into(),
        currency: "usd".into(),
        units: vec![unit(
            "credit",
            "credit",
            Source::Meter {
                meter: "credits_used".into(),
            },
            OverTime::Sum,
        )],
        charges: vec![charge(
            "credits",
            "Credit overage",
            Some("credit"),
            Price::PerUnit {
                rate: dollars("0.12"),
            },
        )],
    };
    let mut c = contract(
        "fixture-4-credits",
        "Saltmarsh Labs",
        list,
        day(2026, 1, 1),
        Timing::Advance,
    );
    c.credits = Some(Credits {
        currency: None,
        charge: "credits".into(),
        grant: Qty::units(1_000),
        price: 10_000,
        rollover: 1,
        max_balance: Some(Qty::units(1_500)),
    });
    c
}

/// fixture 5: a ramped annual commit with a true-up
#[must_use]
pub fn ramped_commit() -> Contract {
    let list = Plan {
        id: "compute".into(),
        name: "Compute".into(),
        currency: "usd".into(),
        units: vec![unit(
            "job",
            "job",
            Source::Meter {
                meter: "jobs".into(),
            },
            OverTime::Sum,
        )],
        charges: vec![charge(
            "compute",
            "Compute jobs",
            Some("job"),
            Price::PerUnit {
                rate: dollars("0.05"),
            },
        )],
    };
    let mut c = contract(
        "fixture-5-ramped-commit",
        "Orchard Robotics",
        list,
        day(2026, 7, 1),
        Timing::Arrears,
    );
    c.end = Some(day(2028, 7, 1));
    c.initial_term_end = Some(day(2028, 7, 1));
    c.overrides = vec![Override::Rate {
        charge: "compute".into(),
        rate: dollars("0.045"),
        window: Window {
            from: Some(day(2027, 7, 1)),
            until: None,
            ..Window::default()
        },
    }];
    c.commit = Some(Commit {
        prepaid: None,
        currency: None,
        years: vec![1_200_000, 1_800_000],
        counts: Counts::Usage,
    });
    c
}

/// fixture 6: two gauges on one meter of running agents, with a price change mid-month. the
/// final count (`last`, 5 included a month) is billed at the price at the month's end; the
/// peak (`max`) at the price of the part where the peak was reached
#[must_use]
pub fn gauges() -> Contract {
    let agents = || Source::Meter {
        meter: "agents".into(),
    };
    let list = Plan {
        id: "agents".into(),
        name: "Agents".into(),
        currency: "usd".into(),
        units: vec![
            unit("agent", "agent", agents(), OverTime::Last),
            unit("peak", "peak agent", agents(), OverTime::Max),
        ],
        charges: vec![
            Charge {
                included: Some(Allowance {
                    units: Qty::units(5),
                    per: AllowancePer::Period,
                    times: None,
                }),
                ..charge(
                    "running",
                    "Agents running at month end",
                    Some("agent"),
                    Price::PerUnit {
                        rate: dollars("2.00"),
                    },
                )
            },
            charge(
                "peak",
                "Peak agents",
                Some("peak"),
                Price::PerUnit {
                    rate: dollars("2.00"),
                },
            ),
        ],
    };
    let mut c = contract(
        "fixture-6-gauges",
        "Orrin Fieldworks",
        list,
        day(2026, 1, 1),
        Timing::Arrears,
    );
    // $3.00 an agent from 16 january until 16 february, list $2.00 before and after
    let window = Window {
        from: Some(day(2026, 1, 16)),
        until: Some(day(2026, 2, 16)),
        ..Window::default()
    };
    c.overrides = ["running", "peak"]
        .into_iter()
        .map(|ch| Override::Rate {
            charge: ch.into(),
            rate: dollars("3.00"),
            window: window.clone(),
        })
        .collect();
    c
}

/// every fixture, for the docs and the golden files
#[must_use]
pub fn all() -> Vec<Contract> {
    vec![
        enterprise(),
        enterprise_tenant_tiers(),
        seat_overage(),
        volume_tiers(),
        prepaid_credits(),
        ramped_commit(),
        gauges(),
    ]
}

fn monthly(meter: &str, from: (i32, u32), months: u32, each: i64) -> Vec<Usage> {
    (0..months)
        .map(|i| {
            let m0 = from.1 - 1 + i;
            let y = from.0 + i32::try_from(m0 / 12).unwrap_or(0);
            usage(day(y, m0 % 12 + 1, 10), meter, "", each)
        })
        .collect()
}

/// fixture 1 usage: april 2026 across three tenants (7,512,345 requests), nothing in may,
/// and 7,500,000 requests in april 2027, after the initial term
#[must_use]
pub fn enterprise_usage() -> Vec<Usage> {
    vec![
        usage(day(2026, 4, 10), "api_requests", "t01", 4_500_000),
        usage(day(2026, 4, 20), "api_requests", "t02", 2_700_000),
        usage(day(2026, 4, 30), "api_requests", "t03", 312_345),
        usage(day(2027, 4, 15), "api_requests", "t01", 7_500_000),
    ]
}

/// fixture 1b usage: 30 active tenants with 50,000 requests each in april 2026 (100 units)
#[must_use]
pub fn tenant_tiers_usage() -> Vec<Usage> {
    (1..=30)
        .map(|i| {
            usage(
                day(2026, 4, 12),
                "api_requests",
                &format!("t{i:02}"),
                50_000,
            )
        })
        .collect()
}

/// fixture 2 usage: 10 seats from 15 january, 12 from 10 february; 12,345 tasks in january, 10,000 in february
#[must_use]
pub fn seat_overage_usage() -> Vec<Usage> {
    vec![
        usage(day(2026, 1, 15), "seats", "", 10),
        usage(day(2026, 1, 20), "tasks", "", 12_345),
        usage(day(2026, 2, 1), "seats", "", 10),
        usage(day(2026, 2, 10), "seats", "", 12),
        usage(day(2026, 2, 15), "tasks", "", 10_000),
    ]
}

/// fixture 3 usage: 10,000 calls, 10,001, 250,000, then none
#[must_use]
pub fn volume_usage() -> Vec<Usage> {
    vec![
        usage(day(2026, 1, 5), "calls", "", 10_000),
        usage(day(2026, 2, 5), "calls", "", 10_001),
        usage(day(2026, 3, 5), "calls", "", 250_000),
    ]
}

/// fixture 4 usage: 600, 1,300, 1,500, 0 and 200 credits from january to may
#[must_use]
pub fn credits_usage() -> Vec<Usage> {
    vec![
        usage(day(2026, 1, 9), "credits_used", "", 600),
        usage(day(2026, 2, 9), "credits_used", "", 1_300),
        usage(day(2026, 3, 9), "credits_used", "", 1_500),
        usage(day(2026, 5, 9), "credits_used", "", 200),
    ]
}

/// fixture 5 usage: 15,000 jobs a month in year 1, 32,000 a month in year 2
#[must_use]
pub fn commit_usage() -> Vec<Usage> {
    let mut u = monthly("jobs", (2026, 7), 12, 15_000);
    u.extend(monthly("jobs", (2027, 7), 12, 32_000));
    u
}

/// fixture 6 usage: the gauge rises in january (4 agents on the 5th, 9 on the 25th) and falls
/// in february (12 on the 3rd, 6 on the 20th)
#[must_use]
pub fn gauges_usage() -> Vec<Usage> {
    vec![
        usage(day(2026, 1, 5), "agents", "", 4),
        usage(day(2026, 1, 25), "agents", "", 9),
        usage(day(2026, 2, 3), "agents", "", 12),
        usage(day(2026, 2, 20), "agents", "", 6),
    ]
}

/// every fixture with its usage and the day it is billed through: what the golden files hold
#[must_use]
pub fn cases() -> Vec<(Contract, Vec<Usage>, NaiveDate)> {
    let mut credits = prepaid_credits();
    credits.end = Some(day(2026, 7, 1));
    vec![
        (enterprise(), enterprise_usage(), day(2027, 5, 1)),
        (
            enterprise_tenant_tiers(),
            tenant_tiers_usage(),
            day(2026, 5, 1),
        ),
        (seat_overage(), seat_overage_usage(), day(2026, 4, 1)),
        (volume_tiers(), volume_usage(), day(2026, 5, 1)),
        (credits, credits_usage(), day(2026, 7, 1)),
        (ramped_commit(), commit_usage(), day(2028, 7, 1)),
        (gauges(), gauges_usage(), day(2026, 3, 1)),
    ]
}

/// a `last` gauge across a mid-month price swap, $1.00 an agent then $5.00 from 16 january,
/// as Stripe's sandbox billed it on 5 dec 2026 for each `proration_behavior`
fn stripe_gauge(id: &str, proration: Proration, until: Option<NaiveDate>) -> Contract {
    let list = Plan {
        id: "agents".into(),
        name: "Agents".into(),
        currency: "usd".into(),
        units: vec![unit(
            "agent",
            "agent",
            Source::Meter {
                meter: "agents".into(),
            },
            OverTime::Last,
        )],
        charges: vec![charge(
            "running",
            "Agents running",
            Some("agent"),
            Price::PerUnit {
                rate: dollars("1.00"),
            },
        )],
    };
    let mut c = contract(
        id,
        "Orrin Fieldworks",
        list,
        day(2026, 1, 1),
        Timing::Arrears,
    );
    c.billing.proration = Some(proration);
    c.overrides = vec![Override::Rate {
        charge: "running".into(),
        rate: dollars("5.00"),
        window: Window {
            from: Some(day(2026, 1, 16)),
            until,
            ..Window::default()
        },
    }];
    c
}

/// the stripe gauge cases: 10 then 7 agents before the swap, 3 after
fn swap_usage(after: bool) -> Vec<Usage> {
    let mut u = vec![
        usage(day(2026, 1, 3), "agents", "", 10),
        usage(day(2026, 1, 9), "agents", "", 7),
    ];
    if after {
        u.push(usage(day(2026, 1, 20), "agents", "", 3));
    }
    u
}

/// the Stripe sandbox run itself, all on one day: 10 at 10:00 and 7 at 10:05 UTC on 5
/// january, the swap to $5.00 at 10:10, then 3 at 10:15 (or nothing after the swap)
fn same_day(id: &str, proration: Proration, after: bool) -> (Contract, Vec<Usage>, NaiveDate) {
    let mut c = stripe_gauge(id, proration, None);
    c.overrides = vec![Override::Rate {
        charge: "running".into(),
        rate: dollars("5.00"),
        window: Window {
            from: Some(day(2026, 1, 5)),
            from_time: NaiveTime::from_hms_opt(10, 10, 0),
            ..Window::default()
        },
    }];
    let on = day(2026, 1, 5);
    let mut u = vec![
        usage_at(on, 10, 0, "agents", 10),
        usage_at(on, 10, 5, "agents", 7),
    ];
    if after {
        u.push(usage_at(on, 10, 15, "agents", 3));
    }
    (c, u, day(2026, 2, 1))
}

/// the Stripe sandbox cases of a `last` gauge across a price swap, billed through the day
/// Stripe's invoice would be. the first three spread the run over days: `create_prorations`
/// (7 at $1 + 3 at $5 = $22), `none` (only 3 at $5 = $15; in february a swap back to $1 on
/// the 16th with no value after it bills $0), and `create_prorations` with no value after
/// the swap (7 at $1 + 0 at $5 = $7). the last four are the run as Stripe saw it, on one day
/// with the swap at a time of day: $22, $15, and with nothing after the swap $7 and $0
#[must_use]
pub fn stripe_gauge_cases() -> Vec<(Contract, Vec<Usage>, NaiveDate)> {
    let mut none_usage = swap_usage(true);
    none_usage.push(usage(day(2026, 2, 5), "agents", "", 4));
    vec![
        (
            stripe_gauge(
                "stripe-gauge-1-create-prorations",
                Proration::CreateProrations,
                None,
            ),
            swap_usage(true),
            day(2026, 2, 1),
        ),
        (
            stripe_gauge(
                "stripe-gauge-2-none",
                Proration::NewPriceOnly,
                Some(day(2026, 2, 16)),
            ),
            none_usage,
            day(2026, 3, 1),
        ),
        (
            stripe_gauge(
                "stripe-gauge-3-no-value-after-the-swap",
                Proration::CreateProrations,
                None,
            ),
            swap_usage(false),
            day(2026, 2, 1),
        ),
        same_day(
            "stripe-gauge-4-same-day-create-prorations",
            Proration::CreateProrations,
            true,
        ),
        same_day(
            "stripe-gauge-5-same-day-none",
            Proration::NewPriceOnly,
            true,
        ),
        same_day(
            "stripe-gauge-6-same-day-create-prorations-no-value-after",
            Proration::CreateProrations,
            false,
        ),
        same_day(
            "stripe-gauge-7-same-day-none-no-value-after",
            Proration::NewPriceOnly,
            false,
        ),
    ]
}
