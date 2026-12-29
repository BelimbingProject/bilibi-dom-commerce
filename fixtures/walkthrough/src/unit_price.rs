//! Unit prices finer than the currency's places: the price is kept as entered
//! on every document made from the line, and only the line amounts round.
use crate::{
    check,
    quotation_print_email::{download_quotation_pdf, printed_words},
    write, Held, COMPANY, TENANT,
};
use bilibi_agent_api::{
    page::PageContracts,
    plans::{PlannedOperation, Plans},
};
use bilibi_authz::grants::{Direct, Grants};
use bilibi_database::{page_write, Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::download::DownloadService;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use bilibi_walkthrough_fixture::Checking;
use serde_json::{json, Value};
use std::collections::HashMap;

/// `(unit_price, subtotal)` of each line, then subtotal, tax and total.
fn figures(facts: &Value) -> (Vec<(&str, &str)>, [&str; 3]) {
    (
        facts["lines"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|line| {
                (
                    line["unit_price"].as_str().unwrap_or(""),
                    line["subtotal"].as_str().unwrap_or(""),
                )
            })
            .collect(),
        ["subtotal", "tax_total", "total"].map(|key| facts[key].as_str().unwrap_or("")),
    )
}

pub(crate) async fn run(
    db: &mut Db,
    services: &Services,
    plans: &Plans,
    checking: &Checking,
    manager: &Scope,
    grants: &Grants,
    admin: &Scope,
) -> Result<()> {
    let line = |price: &str, quantity: &str, rate: &str| {
        json!({
            "description": "Small part",
            "quantity": quantity,
            "unit": "piece",
            "unit_price": price,
            "tax_code": if rate == "0" { "NONE" } else { "SERVICE" },
            "tax_rate": rate,
        })
    };
    let draft = |currency: &str, lines: Value| {
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": currency,
            "valid_until": "2999-12-31",
            "lines": lines,
        })
    };

    let quote = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.create",
        draft(
            "MYR",
            json!([
                line("0.0125", "1000", "0"),
                line("0.125", "3", "8"),
                line("0.125000", "3", "0"),
                line("0.015", "67", "0"),
                line("10", "1", "0"),
            ]),
        ),
    )
    .await?;
    // 3 x 0.125 is 0.375 and 67 x 0.015 is 1.005: each line rounds up before
    // it is added, so the subtotal is 24.27 and not 24.26.
    let expected = (
        vec![
            ("0.0125", "12.50"),
            ("0.125", "0.38"),
            ("0.125", "0.38"),
            ("0.015", "1.01"),
            ("10.00", "10.00"),
        ],
        ["24.27", "0.03", "24.30"],
    );
    check(
        figures(&quote["record"]["facts"]) == expected,
        "a fine unit price is kept as entered, each line rounds half away from zero and totals add the rounded lines",
    )?;
    let quote_id = quote["id"].as_i64().ok_or(Error::Invalid)?;

    let path = HashMap::from([("id".into(), quote_id.to_string())]);
    let page = services
        .get::<PageService<Scope, Error>>("commerce/sales.pages")?
        .0
        .render(PageRequest {
            db,
            operation: "quotation",
            scope: Some(manager),
            path: &path,
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .html;
    check(
        page.contains("value=\"0.0125\"") && !page.contains("0.125000"),
        "the draft page shows the fine price without trailing zeros",
    )?;

    let patched = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.patch_lines",
        json!({
            "company_id": COMPANY, "id": quote_id, "revision": 1,
            "changes": [{"action": "update", "line_number": 1, "description": "Small part, packed"}],
        }),
    )
    .await?;
    check(
        figures(&patched["record"]["facts"]) == expected,
        "editing another field of a line leaves its fine price alone",
    )?;

    let copy = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.duplicate",
        json!({"company_id": COMPANY, "id": quote_id}),
    )
    .await?;
    check(
        figures(&copy["record"]["facts"]) == expected,
        "a duplicated quotation has the same prices and amounts",
    )?;

    write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.transition",
        json!({"company_id": COMPANY, "id": quote_id, "revision": 2, "status": "accepted"}),
    )
    .await?;
    let order = write(
        db,
        plans,
        manager,
        "commerce.sales.order.create",
        json!({"company_id": COMPANY, "quotation_id": quote_id}),
    )
    .await?;
    let order_id = order["id"].as_i64().ok_or(Error::Invalid)?;
    write(
        db,
        plans,
        manager,
        "commerce.sales.order.transition",
        json!({"company_id": COMPANY, "id": order_id, "revision": 1, "status": "confirmed"}),
    )
    .await?;
    check(
        figures(&order["record"]["facts"]) == expected,
        "the sales order takes the quotation's prices and amounts",
    )?;
    let event: Value = checking
        .query_one(
            "SELECT payload FROM base_events WHERE tenant_id=$1 AND name='commerce/sales.order_confirmed' AND subject=$2 AND (payload->>'part_index')='1'",
            &[&TENANT, &format!("order:{order_id}")],
        )
        .await?
        .get(0);
    check(
        event["lines"][0]["unit_price"] == "0.0125" && event["lines"][0]["subtotal"] == "12.50",
        "the confirmed order event gives invoice consumers the fine price and the rounded amount",
    )?;
    let requoted = write(
        db,
        plans,
        manager,
        "commerce.sales.order.copy_to_quotation",
        json!({"company_id": COMPANY, "id": order_id}),
    )
    .await?;
    check(
        figures(&requoted["record"]["facts"]) == expected,
        "copying the order to a quotation keeps the prices and amounts",
    )?;

    let delivery = write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.create",
        json!({"company_id": COMPANY, "order_id": order_id}),
    )
    .await?;
    write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.transition",
        json!({"company_id": COMPANY, "id": delivery["id"], "revision": 1, "status": "delivered"}),
    )
    .await?;
    grants
        .set_direct(
            db,
            admin,
            manager.user(),
            "commerce.sales.confirm",
            Some(Direct::Deny),
        )
        .await?;
    let ordinary_return = async {
        let returned = write(
            db,
            plans,
            manager,
            "commerce.sales.return.create",
            json!({
                "company_id": COMPANY, "order_id": order_id,
                "lines": [
                    {"order_line_number": 1, "quantity": "500"},
                    {"order_line_number": 2, "quantity": "1"},
                ],
            }),
        )
        .await?;
        write(
            db,
            plans,
            manager,
            "commerce.sales.return.transition",
            json!({"company_id": COMPANY, "id": returned["id"], "revision": 1, "status": "received"}),
        )
        .await
    }
    .await;
    grants
        .set_direct(db, admin, manager.user(), "commerce.sales.confirm", None)
        .await?;
    let returned = ordinary_return?;
    check(
        returned["record"]["status"] == "received"
            && figures(&returned["record"]["facts"])
                == (
                    vec![("0.0125", "6.25"), ("0.125", "0.13")],
                    ["6.38", "0.01", "6.39"],
                ),
        "an ordinary partial return can be created and received without Confirm and credits the fine price",
    )?;

    let download =
        services.get::<DownloadService<Scope, Error>>("commerce/sales.quotation-print")?;
    let pages = services.get::<PageService<Scope, Error>>("commerce/sales.pages")?;
    let empty = HashMap::new();
    for (currency, price, quantity, kept, subtotal, listed) in [
        ("JPY", "1250.5", "3", "1250.5", "3752", "3,752 JPY"),
        ("KWD", "1.5", "1000", "1.500", "1500.000", "1,500.000 KWD"),
        ("MYR", "0.0001", "1250", "0.0001", "0.13", "0.13 MYR"),
    ] {
        let made = write(
            db,
            plans,
            manager,
            "commerce.sales.quotation.create",
            draft(currency, json!([line(price, quantity, "0")])),
        )
        .await?;
        check(
            figures(&made["record"]["facts"]).0 == [(kept, subtotal)],
            &format!("{quantity} x {price} {currency} keeps {kept} and amounts to {subtotal}"),
        )?;
        let amount = listed.trim_end_matches(char::is_alphabetic).trim_end();
        let id = made["id"].as_i64().ok_or(Error::Invalid)?;
        let pdf = download_quotation_pdf(&download, db, manager, id).await?;
        let printed = printed_words(&pdf.bytes)?;
        let shown_price = match currency {
            "JPY" => "1,250.5",
            _ => kept,
        };
        check(
            printed.contains(&format!("{currency} {amount}")) && printed.contains(shown_price),
            &format!("the PDF prints {currency} {amount} and the price {shown_price}"),
        )?;
        let path = HashMap::from([("id".into(), id.to_string())]);
        let mut open = pages
            .0
            .mount(PageRequest {
                db,
                operation: "quotation",
                scope: Some(manager),
                path: &path,
                query: &empty,
                body: &[],
                framed: false,
            })
            .await?
            .ok_or(Error::Internal)?;
        let preview = open
            .update(LiveRequest {
                db,
                scope: manager,
                credential: "",
                input: LiveInput::Event(&json!({"type": "open_preview"})),
            })
            .await?
            .html;
        let list = pages
            .0
            .render(PageRequest {
                db,
                operation: "quotations",
                scope: Some(manager),
                path: &empty,
                query: &empty,
                body: &[],
                framed: false,
            })
            .await?
            .html;
        check(
            preview.contains(amount) && preview.contains(shown_price) && list.contains(listed),
            &format!("the preview shows {amount} and {shown_price}, and the list {listed}"),
        )?;
    }

    let refused = plans
        .preview(
            db,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.quotation.create".into(),
                input: draft("MYR", json!([line("0.01255", "1000", "0")])),
            }],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    check(
        refused["valid"] == false
            && refused["results"][0]["error"]["fields"]["unit_price"][0]
                .as_str()
                .is_some_and(|message| message.contains("up to four decimals")),
        "a fifth decimal is refused, not rounded",
    )?;

    let dropped = HashMap::from([("drop".to_string(), "company:2".to_string())]);
    let form = pages
        .0
        .render(PageRequest {
            db,
            operation: "orders",
            scope: Some(manager),
            path: &empty,
            query: &dropped,
            body: &[],
            framed: false,
        })
        .await?
        .html;
    check(
        form.contains("New sales order") && form.contains(r#"value="counter_on_account""#),
        "an order started from a dropped customer can be posted as a counter sale",
    )?;

    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let credential = services
        .get::<bilibi_user::UserService>("core/user.accounts")?
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Invalid)?
        .token;
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "quotations",
            scope: Some(manager),
            path: &empty,
            query: &empty,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    for input in [
        LiveInput::Params(&empty),
        LiveInput::Event(&json!({"type": "new"})),
    ] {
        state
            .update(LiveRequest {
                db,
                scope: manager,
                credential: &credential,
                input,
            })
            .await?;
    }
    let event = json!({
        "type": "create_quotation",
        "form[company_id]": COMPANY.to_string(),
        "form[customer_kind]": "company",
        "form[customer_code]": "company_002",
        "form[currency_code]": "MYR",
        "form[valid_until]": "2999-12-31",
        "form[line_0_description]": "Small part",
        "form[line_0_quantity]": "1000",
        "form[line_0_unit]": "piece",
        "form[line_0_unit_price]": "0.01255",
        "form[line_0_tax_code]": "NONE",
        "form[line_0_tax_rate]": "0",
    });
    let form = page_write::during(
        page_write::Event {
            service: "commerce/sales.pages",
            name: "create_quotation".into(),
            permit: contracts.permit("commerce/sales.pages", "create_quotation"),
        },
        state.update(LiveRequest {
            db,
            scope: manager,
            credential: &credential,
            input: LiveInput::Event(&event),
        }),
    )
    .await?
    .html;
    check(
        form.contains(
            "The record was not saved. Enter a price of zero or more, with up to four decimals.",
        ),
        "the new quotation form says why a price was refused",
    )?;

    let product = write(
        db,
        plans,
        manager,
        "core.product.create",
        json!({"code": "FINE-P1", "name": "Fine Part", "kind": "goods", "base_unit": "piece"}),
    )
    .await?;
    let tier = |price: &str| {
        json!({
            "company_id": COMPANY,
            "target_kind": "customer",
            "customer_kind": "company",
            "customer_code": "company_002",
            "product_id": product["id"],
            "currency_code": "MYR",
            "unit_price": price,
        })
    };
    let refused = plans
        .preview(
            db,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.price_tier.create".into(),
                input: tier("0.01255"),
            }],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    check(
        refused["valid"] == false
            && refused["results"][0]["error"]["fields"]["unit_price"][0]
                .as_str()
                .is_some_and(|message| message.contains("up to four decimals")),
        "a fifth decimal on a price tier is refused, not rounded",
    )?;
    let saved = write(
        db,
        plans,
        manager,
        "commerce.sales.price_tier.create",
        tier("0.0125"),
    )
    .await?;
    let stored: String = checking
        .query_one(
            "SELECT unit_price::text FROM commerce_sales_price_tiers WHERE tenant_id=$1 AND product_id=$2",
            &[&TENANT, &product["id"].as_i64().ok_or(Error::Invalid)?],
        )
        .await?
        .get(0);
    let prices = services
        .get::<PageService<Scope, Error>>("commerce/sales.pages")?
        .0
        .render(PageRequest {
            db,
            operation: "customer_prices",
            scope: Some(manager),
            path: &HashMap::new(),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .html;
    check(
        stored == "0.0125" && prices.contains("0.0125"),
        &format!(
            "a fine tier price is stored and shown as entered: {}",
            saved["id"]
        ),
    )?;

    let from_tier = json!({"product_id": product["id"], "quantity": "1000", "tax_code": "NONE", "tax_rate": "0"});
    let tiered = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.create",
        draft("MYR", json!([from_tier])),
    )
    .await?;
    let updated = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.update",
        json!({"company_id": COMPANY, "id": tiered["id"], "revision": 1, "lines": [from_tier]}),
    )
    .await?;
    let mut added = from_tier.clone();
    added["action"] = json!("add");
    let appended = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.patch_lines",
        json!({"company_id": COMPANY, "id": tiered["id"], "revision": 2, "changes": [added]}),
    )
    .await?;
    check(
        figures(&tiered["record"]["facts"]).0 == [("0.0125", "12.50")]
            && figures(&updated["record"]["facts"]).0 == [("0.0125", "12.50")]
            && figures(&appended["record"]["facts"]).0
                == [("0.0125", "12.50"), ("0.0125", "12.50")],
        "a line without a unit price takes the tier's exact price on create, update and patch_lines",
    )
}
