//! End-to-end proof that automatic sales unit prices follow later quantity,
//! customer, currency and pricing-date changes on both new forms and saved
//! drafts while leaving manually entered prices untouched.
use crate::{check, write, COMPANY, TENANT};
use bilibi_agent_api::{page::PageContracts, plans::Plans};
use bilibi_commerce_sales::Sales;
use bilibi_database::{page_write, Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use serde_json::{json, Value};
use std::collections::HashMap;

async fn fire(
    state: &mut Box<dyn bilibi_ui::page::LiveState<Scope, Error>>,
    contracts: &PageContracts,
    db: &mut Db,
    scope: &Scope,
    credential: &str,
    event: &Value,
    permitted: bool,
) -> Result<(String, Option<String>)> {
    let req = LiveRequest {
        db,
        scope,
        credential,
        input: LiveInput::Event(event),
    };
    let body = if permitted {
        let name = event["type"].as_str().unwrap_or_default().to_owned();
        let permit = contracts.permit("commerce/sales.pages", &name);
        page_write::during(
            page_write::Event {
                service: "commerce/sales.pages",
                name,
                permit,
            },
            state.update(req),
        )
        .await?
    } else {
        state.update(req).await?
    };
    Ok((body.html, body.redirect))
}

fn has_price(html: &str, value: &str) -> bool {
    let baseline = format!(r#"name="form[line_0_unit_price_baseline]" value="{value}""#);
    let field = html
        .split_once(r#"name="form[line_0_unit_price]""#)
        .and_then(|(_, rest)| rest.split_once('>'))
        .map(|(attrs, _)| attrs.contains(&format!(r#"value="{value}""#)))
        .unwrap_or(false);
    field && html.contains(&baseline)
}

pub(crate) async fn run(
    db: &mut Db,
    services: &Services,
    plans: &Plans,
    sales: &Sales,
    checking: &bilibi_walkthrough_fixture::Checking,
    manager: &Scope,
) -> Result<()> {
    let pages = services.get::<PageService<Scope, Error>>("commerce/sales.pages")?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let credential = users
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Invalid)?
        .token;

    let prod = write(
        db,
        plans,
        manager,
        "core.product.create",
        json!({
            "code": "FOLLOW-P1",
            "name": "Tiered Valve",
            "kind": "goods",
            "base_unit": "pcs"
        }),
    )
    .await?;
    let prod_id = prod["id"].as_i64().ok_or(Error::Invalid)?;

    for (currency, effective_on, amount) in [
        ("MYR", "2026-01-01", "100.00"),
        ("MYR", "2026-07-01", "120.00"),
        ("USD", "2026-01-01", "25.00"),
    ] {
        write(
            db,
            plans,
            manager,
            "core.product.price.add",
            json!({
                "product": prod_id,
                "company_id": COMPANY,
                "currency": currency,
                "effective_on": effective_on,
                "amount": amount,
            }),
        )
        .await?;
    }

    let customer_a_id: i64 = checking
        .query_one(
            "SELECT id FROM companies WHERE tenant_id=$1 AND code='company_002'",
            &[&TENANT],
        )
        .await?
        .get(0);
    let vip = write(
        db,
        plans,
        manager,
        "core.company.create",
        json!({"code": "FOLLOW-VIP", "name": "Follow VIP Buyer"}),
    )
    .await?;
    let vip_id = vip["record"]["id"]
        .as_i64()
        .or_else(|| vip["id"].as_i64())
        .ok_or(Error::Invalid)?;

    // Customer A bulk break: 50+ -> MYR 80.00. VIP customer: 1+ -> 90.00, 50+ -> 70.00.
    for (code, min_qty, price) in [
        ("company_002", Some("50"), "80.00"),
        ("FOLLOW-VIP", None, "90.00"),
        ("FOLLOW-VIP", Some("50"), "70.00"),
    ] {
        let mut tier = json!({
            "company_id": COMPANY,
            "target_kind": "customer",
            "customer_kind": "company",
            "customer_code": code,
            "product_id": prod_id,
            "currency_code": "MYR",
            "unit_price": price,
            "valid_from": "2026-01-01",
        });
        if let Some(min_qty) = min_qty {
            tier["min_quantity"] = json!(min_qty);
        }
        write(db, plans, manager, "commerce.sales.price_tier.create", tier).await?;
    }

    // 1. Create form: pick product first, then change quantity, customer, date, currency.
    let empty = HashMap::new();
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "orders",
            scope: Some(manager),
            path: &empty,
            query: &empty,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    state
        .update(LiveRequest {
            db,
            scope: manager,
            credential: &credential,
            input: LiveInput::Params(&empty),
        })
        .await?;
    fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({"type": "new"}),
        false,
    )
    .await?;
    fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({
            "type": "draft",
            "form[company_id]": COMPANY.to_string(),
            "form[currency_code]": "MYR",
            "form[price_on]": "2026-06-15",
        }),
        false,
    )
    .await?;
    fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({"type": "pick_customer", "record": format!("company:{customer_a_id}")}),
        false,
    )
    .await?;
    let (html, _) = fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({"type": "pick_product_0", "record": format!("product:{prod_id}")}),
        false,
    )
    .await?;
    check(
        has_price(&html, "100.00"),
        "picking product on new order fills qty-1 price 100.00",
    )?;

    // Typing quantity 50 updates automatic price to 80.00.
    let (html, _) = fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({
            "type": "draft",
            "form[company_id]": COMPANY.to_string(),
            "form[currency_code]": "MYR",
            "form[price_on]": "2026-06-15",
            "form[line_0_description]": "Tiered Valve",
            "form[line_0_quantity]": "50",
            "form[line_0_unit]": "pcs",
            "form[line_0_unit_price]": "100.00",
            "form[line_0_unit_price_baseline]": "100.00",
        }),
        false,
    )
    .await?;
    check(
        has_price(&html, "80.00"),
        "typing quantity 50 updates automatic unit price to bulk tier 80.00",
    )?;

    // Changing customer to VIP updates automatic price to 70.00.
    let (html, _) = fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({"type": "pick_customer", "record": format!("company:{vip_id}")}),
        false,
    )
    .await?;
    check(
        has_price(&html, "70.00"),
        "changing customer on new order updates automatic unit price to VIP tier 70.00",
    )?;

    // Clearing customer and moving pricing date to 2026-07-15 updates to 120.00.
    fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({"type": "clear_customer"}),
        false,
    )
    .await?;
    let (html, _) = fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({
            "type": "draft",
            "form[company_id]": COMPANY.to_string(),
            "form[currency_code]": "MYR",
            "form[price_on]": "2026-07-15",
            "form[line_0_description]": "Tiered Valve",
            "form[line_0_quantity]": "50",
            "form[line_0_unit]": "pcs",
            "form[line_0_unit_price]": "100.00",
            "form[line_0_unit_price_baseline]": "100.00",
        }),
        false,
    )
    .await?;
    check(
        has_price(&html, "120.00"),
        "changing pricing date on new order updates automatic unit price to 120.00",
    )?;

    // Switching currency to USD updates to 25.00; EUR clears stale price and reports missing price.
    let (html, _) = fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({
            "type": "draft",
            "form[company_id]": COMPANY.to_string(),
            "form[currency_code]": "USD",
            "form[price_on]": "2026-07-15",
            "form[line_0_description]": "Tiered Valve",
            "form[line_0_quantity]": "50",
            "form[line_0_unit]": "pcs",
            "form[line_0_unit_price]": "120.00",
            "form[line_0_unit_price_baseline]": "120.00",
        }),
        false,
    )
    .await?;
    check(
        has_price(&html, "25.00"),
        "changing currency to USD updates automatic unit price to 25.00",
    )?;

    let (html, _) = fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({
            "type": "draft",
            "form[company_id]": COMPANY.to_string(),
            "form[currency_code]": "EUR",
            "form[price_on]": "2026-07-15",
            "form[line_0_description]": "Tiered Valve",
            "form[line_0_quantity]": "50",
            "form[line_0_unit]": "pcs",
            "form[line_0_unit_price]": "25.00",
            "form[line_0_unit_price_baseline]": "25.00",
        }),
        false,
    )
    .await?;
    check(
        has_price(&html, "") && html.contains("No default price found."),
        "switching to a currency without a price clears the stale price and shows an error",
    )?;

    // Typing a custom price overrides automatic pricing across later changes.
    let (html, _) = fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({
            "type": "draft",
            "form[company_id]": COMPANY.to_string(),
            "form[currency_code]": "MYR",
            "form[price_on]": "2026-06-15",
            "form[line_0_description]": "Tiered Valve",
            "form[line_0_quantity]": "50",
            "form[line_0_unit]": "pcs",
            "form[line_0_unit_price]": "77.50",
            "form[line_0_unit_price_baseline]": "",
        }),
        false,
    )
    .await?;
    check(
        has_price(&html, "77.50"),
        "a typed unit price is kept when currency and date change",
    )?;

    let (html, _) = fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({"type": "pick_customer", "record": format!("company:{vip_id}")}),
        false,
    )
    .await?;
    check(
        has_price(&html, "77.50"),
        "a typed unit price is never overwritten when customer changes",
    )?;

    // Clearing the typed price restores automatic pricing (VIP qty 50 -> 70.00).
    let (html, _) = fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({
            "type": "draft",
            "form[company_id]": COMPANY.to_string(),
            "form[currency_code]": "MYR",
            "form[price_on]": "2026-06-15",
            "form[line_0_description]": "Tiered Valve",
            "form[line_0_quantity]": "50",
            "form[line_0_unit]": "pcs",
            "form[line_0_unit_price]": "",
            "form[line_0_unit_price_baseline]": "77.50",
        }),
        false,
    )
    .await?;
    check(
        has_price(&html, "70.00"),
        "clearing a typed unit price restores the automatic price",
    )?;

    // Submitting directly with a newly typed quantity (before debounce) saves the new tier price.
    fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({"type": "pick_customer", "record": format!("company:{customer_a_id}")}),
        false,
    )
    .await?;
    let (html, _) = fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({
            "type": "draft",
            "form[company_id]": COMPANY.to_string(),
            "form[currency_code]": "MYR",
            "form[price_on]": "2026-06-15",
            "form[line_0_description]": "Tiered Valve",
            "form[line_0_quantity]": "1",
            "form[line_0_unit]": "pcs",
            "form[line_0_unit_price]": "70.00",
            "form[line_0_unit_price_baseline]": "70.00",
        }),
        false,
    )
    .await?;
    check(
        has_price(&html, "100.00"),
        "lowering quantity back to 1 restores qty-1 price 100.00",
    )?;

    let (_, redirect) = fire(
        &mut state,
        &contracts,
        db,
        manager,
        &credential,
        &json!({
            "type": "create_order",
            "form[company_id]": COMPANY.to_string(),
            "form[currency_code]": "MYR",
            "form[price_on]": "2026-06-15",
            "form[line_0_description]": "Tiered Valve",
            "form[line_0_quantity]": "50",
            "form[line_0_unit]": "pcs",
            "form[line_0_unit_price]": "100.00",
            "form[line_0_unit_price_baseline]": "100.00",
            "form[line_0_tax_code]": "NONE",
            "form[line_0_tax_rate]": "0",
        }),
        true,
    )
    .await?;
    let order_id = redirect
        .as_deref()
        .and_then(|u| u.strip_prefix("/commerce/sales-orders/"))
        .and_then(|s| s.parse::<i64>().ok())
        .ok_or(Error::Invalid)?;
    let saved_order = sales.get(db, manager, COMPANY, "order", order_id).await?;
    check(
        saved_order.facts["lines"][0]["unit_price"] == "80.00"
            && saved_order.facts["subtotal"] == "4000.00",
        "saving a new order right after typing qty 50 saves the bulk tier price 80.00",
    )?;

    // 2. Saved draft detail page: worksheet qty change + inline customer, date and currency changes.
    let draft = write(
        db,
        plans,
        manager,
        "commerce.sales.order.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "price_on": "2026-06-15",
            "lines": [
                {
                    "product_id": prod_id,
                    "quantity": "1",
                    "tax_code": "NONE",
                    "tax_rate": "0"
                },
                {
                    "product_id": prod_id,
                    "quantity": "1",
                    "unit_price": "65.00",
                    "tax_code": "NONE",
                    "tax_rate": "0"
                }
            ]
        }),
    )
    .await?;
    let draft_id = draft["id"].as_i64().ok_or(Error::Invalid)?;

    let path = HashMap::from([("id".into(), draft_id.to_string())]);
    let mut detail = pages
        .0
        .mount(PageRequest {
            db,
            operation: "order",
            scope: Some(manager),
            path: &path,
            query: &empty,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    detail
        .update(LiveRequest {
            db,
            scope: manager,
            credential: &credential,
            input: LiveInput::Params(&empty),
        })
        .await?;

    // Worksheet qty 1 -> 50 re-prices auto-priced line 1 (100 -> 80) and keeps custom line 2 (65).
    let rows = json!([
        {
            "description": "Tiered Valve",
            "quantity": "50",
            "unit": "pcs",
            "unit_price": "100.00",
            "tax_code": "NONE",
            "tax_rate": "0",
            "_meta": {"product_id": prod_id.to_string(), "product_description": "Tiered Valve"}
        },
        {
            "description": "Tiered Valve",
            "quantity": "50",
            "unit": "pcs",
            "unit_price": "65.00",
            "tax_code": "NONE",
            "tax_rate": "0",
            "_meta": {"product_id": prod_id.to_string(), "product_description": "Tiered Valve"}
        }
    ])
    .to_string();
    let (html, _) = fire(
        &mut detail,
        &contracts,
        db,
        manager,
        &credential,
        &json!({"type": "save_grid_lines", "rows": rows}),
        true,
    )
    .await?;
    let rec = sales.get(db, manager, COMPANY, "order", draft_id).await?;
    check(
        rec.facts["lines"][0]["unit_price"] == "80.00"
            && rec.facts["lines"][1]["unit_price"] == "65.00"
            && html.contains("id=\"commerce-lines-1\""),
        "saved draft worksheet qty edit re-prices automatic line to 80.00, keeps custom 65.00, and remounts grid",
    )?;

    // Inline customer change to VIP re-prices auto line 1 (80 -> 70), keeps custom line 2 (65).
    fire(
        &mut detail,
        &contracts,
        db,
        manager,
        &credential,
        &json!({"type": "pick_customer", "record": format!("company:{vip_id}")}),
        true,
    )
    .await?;
    let rec = sales.get(db, manager, COMPANY, "order", draft_id).await?;
    check(
        rec.facts["lines"][0]["unit_price"] == "70.00"
            && rec.facts["lines"][1]["unit_price"] == "65.00",
        "saved draft customer change re-prices automatic line to VIP 70.00 and keeps custom 65.00",
    )?;

    // Switch back to customer A and qty 1 (100.00), then change pricing date to 2026-07-15 (120.00).
    fire(
        &mut detail,
        &contracts,
        db,
        manager,
        &credential,
        &json!({"type": "pick_customer", "record": format!("company:{customer_a_id}")}),
        true,
    )
    .await?;
    let rows_qty1 = json!([
        {
            "description": "Tiered Valve",
            "quantity": "1",
            "unit": "pcs",
            "unit_price": "80.00",
            "tax_code": "NONE",
            "tax_rate": "0",
            "_meta": {"product_id": prod_id.to_string(), "product_description": "Tiered Valve"}
        },
        {
            "description": "Tiered Valve",
            "quantity": "50",
            "unit": "pcs",
            "unit_price": "65.00",
            "tax_code": "NONE",
            "tax_rate": "0",
            "_meta": {"product_id": prod_id.to_string(), "product_description": "Tiered Valve"}
        }
    ])
    .to_string();
    fire(
        &mut detail,
        &contracts,
        db,
        manager,
        &credential,
        &json!({"type": "save_grid_lines", "rows": rows_qty1}),
        true,
    )
    .await?;
    let rec = sales.get(db, manager, COMPANY, "order", draft_id).await?;
    check(
        rec.facts["lines"][0]["unit_price"] == "100.00",
        "lowering saved draft qty from 50 to 1 restores qty-1 price 100.00",
    )?;

    fire(
        &mut detail,
        &contracts,
        db,
        manager,
        &credential,
        &json!({
            "type": "save_order_field",
            "field": "price_on",
            "value": "2026-07-15",
            "version": rec.revision.to_string(),
        }),
        true,
    )
    .await?;
    let rec = sales.get(db, manager, COMPANY, "order", draft_id).await?;
    check(
        rec.facts["lines"][0]["unit_price"] == "120.00"
            && rec.facts["lines"][1]["unit_price"] == "65.00",
        "saved draft pricing date change re-prices automatic line to 120.00 and keeps custom 65.00",
    )?;

    // Inline currency change to USD re-prices automatic line to 25.00; EUR is refused cleanly.
    fire(
        &mut detail,
        &contracts,
        db,
        manager,
        &credential,
        &json!({
            "type": "save_order_field",
            "field": "currency_code",
            "value": "USD",
            "version": rec.revision.to_string(),
        }),
        true,
    )
    .await?;
    let rec = sales.get(db, manager, COMPANY, "order", draft_id).await?;
    check(
        rec.facts["currency_code"] == "USD"
            && rec.facts["lines"][0]["unit_price"] == "25.00"
            && rec.facts["lines"][1]["unit_price"] == "65.00",
        "saved draft currency change to USD re-prices automatic line to 25.00 and keeps custom 65.00",
    )?;

    let (html, _) = fire(
        &mut detail,
        &contracts,
        db,
        manager,
        &credential,
        &json!({
            "type": "save_order_field",
            "field": "currency_code",
            "value": "EUR",
            "version": rec.revision.to_string(),
        }),
        true,
    )
    .await?;
    let after_eur = sales.get(db, manager, COMPANY, "order", draft_id).await?;
    check(
        after_eur.facts["currency_code"] == "USD"
            && after_eur.revision == rec.revision
            && html.contains("This product has no price"),
        "saved draft currency change to EUR without a EUR price is refused instead of keeping USD figures",
    )?;

    Ok(())
}
