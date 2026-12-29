//! Clear one customer's sale and sell the same product to a walk-in.
use crate::{check, COMPANY, TENANT};
use bilibi_agent_api::page::PageContracts;
use bilibi_database::{page_write, Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use bilibi_walkthrough_fixture::Checking;
use serde_json::{json, Value};
use std::collections::HashMap;

fn payment_version(html: &str) -> Result<&str> {
    html.split_once(r#"id="counter-pay-card""#)
        .and_then(|(_, button)| button.split_once(r#"data-value-version=""#))
        .and_then(|(_, value)| value.split_once('"'))
        .map(|(version, _)| version)
        .ok_or(Error::Invalid)
}

pub(super) async fn run(
    db: &mut Db,
    services: &Services,
    checking: &Checking,
    scope: &Scope,
    customer: i64,
    product: i64,
    walk_in: i64,
) -> Result<()> {
    let pages = services.get::<PageService<Scope, Error>>("commerce/sales.pages")?;
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let login = users
        .login(
            db,
            "manager@example.test",
            bilibi_walkthrough_fixture::PASSWORD,
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let credential = &login.token;
    let query = HashMap::from([("tab".into(), "counter".into())]);
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "orders",
            scope: Some(scope),
            path: &HashMap::new(),
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    state
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Params(&query),
        })
        .await?;

    let tap = json!({"type":"counter_tap_product", "key":product.to_string()});
    let mut html = String::new();
    for event in [
        json!({"type":"counter_company", "form[company_id]":COMPANY.to_string()}),
        json!({"type":"counter_search", "form[product_search]":"Counter tier bun"}),
        tap.clone(),
        json!({"type":"counter_pick_customer", "record":format!("company:{customer}")}),
        json!({"type":"counter_draft", "form[reference]":"abandoned-order", "form[payment_ref]":"old-card"}),
    ] {
        html = state
            .update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Event(&event),
            })
            .await?
            .html;
    }
    check(
        html.contains("7.25 MYR") && html.contains("abandoned-order") && html.contains("old-card"),
        "the named buyer has a tier price and both references",
    )?;
    let abandoned = payment_version(&html)?;
    let clear = json!({"type":"counter_clear_basket"});
    let empty = state
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Event(&clear),
        })
        .await?
        .html;
    check(
        empty.contains("counter-empty-basket") && empty.contains("6.00 MYR"),
        "Clear sale immediately returns the shelf to the walk-in price",
    )?;
    let next = state
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Event(&tap),
        })
        .await?
        .html;
    check(
        !next.contains("counter-customer-chosen")
            && !next.contains("abandoned-order")
            && !next.contains("old-card"),
        "adding the same product starts with no chosen customer or old references",
    )?;

    for version in [abandoned, payment_version(&next)?] {
        let event = json!({"type":"counter_pay", "version":version, "key":"card"});
        let result = page_write::during(
            page_write::Event {
                service: "commerce/sales.pages",
                name: "counter_pay".into(),
                permit: contracts.permit("commerce/sales.pages", "counter_pay"),
            },
            state.update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Event(&event),
            }),
        )
        .await?;
        if version == abandoned {
            check(
                result
                    .html
                    .contains("Check the updated basket before paying"),
                "a queued payment cannot pay the new basket",
            )?;
        } else {
            check(
                result.html.contains("counter-last-receipt"),
                "the new basket produces a receipt",
            )?;
        }
    }
    let facts: Value = checking.query_one(
        "SELECT facts FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='order' ORDER BY id DESC LIMIT 1",
        &[&TENANT, &COMPANY],
    ).await?.get(0);
    check(
        facts["customer_id"] == walk_in
            && facts["customer_kind"] == "person"
            && facts["lines"][0]["unit_price"] == "6.00"
            && facts["reference"]
                .as_str()
                .is_some_and(|r| r.starts_with("Counter sale ")),
        "the next order posts at the walk-in price and account with a fresh reference",
    )?;

    let orders = pages
        .0
        .render(PageRequest {
            db,
            operation: "orders",
            scope: Some(scope),
            path: &HashMap::new(),
            query: &HashMap::from([
                ("company".into(), COMPANY.to_string()),
                ("status".into(), "delivered".into()),
            ]),
            body: &[],
            framed: false,
        })
        .await?
        .html;
    check(
        orders.contains("All delivered")
            && orders.contains(r#"data-phone-label="Delivery""#)
            && orders.contains(r#"data-phone-label="Order date""#)
            && orders.contains(r#"data-phone-label="Number""#),
        "the delivered list shows delivery progress, date and order number on phones",
    )
}
