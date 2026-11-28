//! Port of `src/widgets/builtin/finance/providers.tsx`: one revenue tile per payment provider
//! (Stripe, Polar, Lemon Squeezy, Paddle, Gumroad, Shopify, Dodo Payments).

use serde_json::{Map, Value, json};

use super::shared::{RevenueSpec, cfg_str, revenue_defaults, revenue_widget};
use crate::services::finance_providers::{
    Revenue, Task, dodo_revenue, gumroad_revenue, lemon_revenue, paddle_revenue, polar_revenue, shopify_revenue,
    stripe_revenue,
};
use crate::widgets::{Definition, Setting};

fn label(placeholder: &str) -> Setting {
    Setting::text("label", "Tytuł", placeholder, false)
}

fn env() -> Setting {
    Setting::choice(
        "env",
        "Środowisko",
        &[("live", "Produkcja"), ("test", "Test (sandbox)")],
    )
}

/// The key of a tile, or None (demo data) while it is empty.
fn key(c: &Map<String, Value>) -> Option<String> {
    Some(cfg_str(c, "key")).filter(|k| !k.is_empty())
}

// ---------------------------------------------------------------- Stripe

fn stripe_defaults() -> Map<String, Value> {
    revenue_defaults("bars", json!({ "label": "Stripe", "key": "" }))
}

fn stripe_settings() -> Vec<Setting> {
    vec![
        label("Stripe"),
        Setting::text("key", "Klucz ograniczony", "rk_live_…", true)
            .describe("Uprawnienie odczytu do Balance (rk_live_…). Pusty pokazuje dane przykładowe."),
    ]
}

fn stripe_load(c: &Map<String, Value>, days: usize) -> Option<Task<Revenue>> {
    let k = key(c)?;
    Some(Box::new(move |cb| stripe_revenue(&k, days, cb)))
}

static STRIPE: RevenueSpec = RevenueSpec {
    kind: "finance-stripe",
    name: "Stripe (wykres)",
    description: "Przychód Stripe w wybranym okresie, z dziennym wykresem i zmianą.",
    brand: ("#635bff", "S"),
    logo: Some("stripe"),
    dashboard: "https://dashboard.stripe.com",
    source: None,
    defaults: stripe_defaults,
    settings: stripe_settings,
    cache_key: "stripe:",
    load: stripe_load,
    chart: "bars",
    gross: true,
};

// ---------------------------------------------------------------- Polar

fn polar_defaults() -> Map<String, Value> {
    revenue_defaults("line", json!({ "label": "Polar", "key": "" }))
}

fn polar_settings() -> Vec<Setting> {
    vec![
        label("Polar"),
        Setting::text("key", "Token organizacji", "polar_oat_…", true)
            .describe("Organization Access Token z zakresem metrics:read. Pusty pokazuje dane przykładowe."),
    ]
}

fn polar_load(c: &Map<String, Value>, days: usize) -> Option<Task<Revenue>> {
    let k = key(c)?;
    Some(Box::new(move |cb| polar_revenue(&k, days, cb)))
}

static POLAR: RevenueSpec = RevenueSpec {
    kind: "finance-polar",
    name: "Polar",
    description: "Przychód Polar (API metryk) w wybranym okresie, z dziennym wykresem.",
    brand: ("#0062ff", "P"),
    logo: None,
    dashboard: "https://polar.sh/dashboard",
    source: None,
    defaults: polar_defaults,
    settings: polar_settings,
    cache_key: "polar:",
    load: polar_load,
    chart: "line",
    gross: true,
};

// ---------------------------------------------------------------- Lemon Squeezy

fn lemon_defaults() -> Map<String, Value> {
    revenue_defaults("bars", json!({ "label": "Lemon Squeezy", "key": "" }))
}

fn lemon_settings() -> Vec<Setting> {
    vec![
        label("Lemon Squeezy"),
        Setting::text("key", "Klucz API", "eyJ0eXAiOiJKV1Qi…", true)
            .describe("Settings › API. Pusty pokazuje dane przykładowe."),
    ]
}

fn lemon_load(c: &Map<String, Value>, days: usize) -> Option<Task<Revenue>> {
    let k = key(c)?;
    Some(Box::new(move |cb| lemon_revenue(&k, days, cb)))
}

static LEMON: RevenueSpec = RevenueSpec {
    kind: "finance-lemonsqueezy",
    name: "Lemon Squeezy",
    description: "Przychód z zamówień Lemon Squeezy w okresie (netto: bez podatków i zwrotów).",
    brand: ("#ffc233", "L"),
    logo: Some("lemonsqueezy"),
    dashboard: "https://app.lemonsqueezy.com/dashboard",
    source: None,
    defaults: lemon_defaults,
    settings: lemon_settings,
    cache_key: "lemon:",
    load: lemon_load,
    chart: "bars",
    gross: true,
};

// ---------------------------------------------------------------- Paddle

fn paddle_defaults() -> Map<String, Value> {
    revenue_defaults("bars", json!({ "label": "Paddle", "key": "", "env": "live" }))
}

fn paddle_settings() -> Vec<Setting> {
    vec![
        label("Paddle"),
        Setting::text("key", "Klucz API", "pdl_live_apikey_…", true).describe(
            "Developer tools › Authentication, z uprawnieniem transaction.read. Pusty pokazuje dane przykładowe.",
        ),
        env(),
    ]
}

fn paddle_load(c: &Map<String, Value>, days: usize) -> Option<Task<Revenue>> {
    let k = key(c)?;
    let sandbox = cfg_str(c, "env") == "test" || k.starts_with("pdl_sdbx");
    Some(Box::new(move |cb| paddle_revenue(&k, sandbox, days, cb)))
}

static PADDLE: RevenueSpec = RevenueSpec {
    kind: "finance-paddle",
    name: "Paddle Billing",
    description: "Zarobki Paddle Billing w okresie (netto: po podatkach i prowizji), w walucie wypłaty.",
    brand: ("#1d1d1f", "P"),
    logo: Some("paddle"),
    dashboard: "https://vendors.paddle.com",
    source: None,
    defaults: paddle_defaults,
    settings: paddle_settings,
    cache_key: "paddle:",
    load: paddle_load,
    chart: "bars",
    gross: true,
};

// ---------------------------------------------------------------- Gumroad

fn gumroad_defaults() -> Map<String, Value> {
    revenue_defaults("bars", json!({ "label": "Gumroad", "key": "" }))
}

fn gumroad_settings() -> Vec<Setting> {
    vec![
        label("Gumroad"),
        Setting::text("key", "Access token", "", true)
            .describe("Settings › Advanced › Applications, zakres view_sales. Pusty pokazuje dane przykładowe."),
    ]
}

fn gumroad_load(c: &Map<String, Value>, days: usize) -> Option<Task<Revenue>> {
    let k = key(c)?;
    Some(Box::new(move |cb| gumroad_revenue(&k, days, cb)))
}

static GUMROAD: RevenueSpec = RevenueSpec {
    kind: "finance-gumroad",
    name: "Gumroad",
    description: "Sprzedaż Gumroad w okresie (netto: po prowizji platformy).",
    brand: ("#ff90e8", "G"),
    logo: Some("gumroad"),
    dashboard: "https://app.gumroad.com/dashboard",
    source: None,
    defaults: gumroad_defaults,
    settings: gumroad_settings,
    cache_key: "gumroad:",
    load: gumroad_load,
    chart: "bars",
    gross: true,
};

// ---------------------------------------------------------------- Shopify

fn shopify_defaults() -> Map<String, Value> {
    revenue_defaults("bars", json!({ "label": "Shopify", "domain": "", "key": "" }))
}

fn shopify_settings() -> Vec<Setting> {
    vec![
        label("Shopify"),
        Setting::text("domain", "Domena sklepu", "mojsklep.myshopify.com", false),
        Setting::text("key", "Token Admin API", "shpat_…", true)
            .describe("Aplikacja niestandardowa z zakresem read_orders. Pusty pokazuje dane przykładowe."),
    ]
}

fn shopify_load(c: &Map<String, Value>, days: usize) -> Option<Task<Revenue>> {
    let k = key(c)?;
    let domain = Some(cfg_str(c, "domain")).filter(|d| !d.is_empty())?;
    Some(Box::new(move |cb| shopify_revenue(&domain, &k, days, cb)))
}

static SHOPIFY: RevenueSpec = RevenueSpec {
    kind: "finance-shopify",
    name: "Shopify",
    description: "Sprzedaż sklepu Shopify w okresie przez Admin API (netto: bez podatków, po zwrotach).",
    brand: ("#5e8e3e", "S"),
    logo: Some("shopify"),
    dashboard: "https://admin.shopify.com",
    source: None,
    defaults: shopify_defaults,
    settings: shopify_settings,
    cache_key: "shopify:",
    load: shopify_load,
    chart: "bars",
    gross: true,
};

// ---------------------------------------------------------------- Dodo Payments

fn dodo_defaults() -> Map<String, Value> {
    revenue_defaults("bars", json!({ "label": "Dodo", "key": "", "env": "live" }))
}

fn dodo_settings() -> Vec<Setting> {
    vec![
        label("Dodo"),
        Setting::text("key", "Klucz API", "", true).describe("Pusty pokazuje dane przykładowe."),
        env(),
    ]
}

fn dodo_load(c: &Map<String, Value>, days: usize) -> Option<Task<Revenue>> {
    let k = key(c)?;
    let test = cfg_str(c, "env") == "test";
    Some(Box::new(move |cb| dodo_revenue(&k, test, days, cb)))
}

static DODO: RevenueSpec = RevenueSpec {
    kind: "finance-dodo",
    name: "Dodo Payments",
    description: "Zrealizowane płatności Dodo Payments w okresie, z dziennym wykresem.",
    brand: ("#111827", "D"),
    logo: None,
    dashboard: "https://app.dodopayments.com",
    source: None,
    defaults: dodo_defaults,
    settings: dodo_settings,
    cache_key: "dodo:",
    load: dodo_load,
    chart: "bars",
    gross: false,
};

pub fn stripe_chart() -> Definition {
    revenue_widget(&STRIPE)
}
pub fn polar() -> Definition {
    revenue_widget(&POLAR)
}
pub fn lemon() -> Definition {
    revenue_widget(&LEMON)
}
pub fn paddle() -> Definition {
    revenue_widget(&PADDLE)
}
pub fn gumroad() -> Definition {
    revenue_widget(&GUMROAD)
}
pub fn shopify() -> Definition {
    revenue_widget(&SHOPIFY)
}
pub fn dodo() -> Definition {
    revenue_widget(&DODO)
}
