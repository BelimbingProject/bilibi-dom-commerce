//! Read the actual draft page against a composition-supplied cost.
use crate::{check, write, COMPANY};
use bilibi_agent_api::plans::Plans;
use bilibi_authz::grants::{Direct, Grants};
use bilibi_commerce_sales::{MANAGE, MARGIN_VIEW};
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::{Contribution, Provenance, Services};
use bilibi_ports::{on_client, Port, PortClient, PortFuture, PortProvider, PORTS};
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

static COST_CALLS: AtomicUsize = AtomicUsize::new(0);

struct CartonCost;
impl PortProvider for CartonCost {
    fn call<'a>(&'a self, client: PortClient<'a>, scope: &'a Scope, body: Value) -> PortFuture<'a> {
        Box::pin(async move {
            COST_CALLS.fetch_add(1, Ordering::SeqCst);
            let company = body["company_id"].as_i64().ok_or(Error::Invalid)?;
            on_client!(client, |sql| bilibi_core::company::authorize_work_target(
                sql,
                scope,
                company,
                MARGIN_VIEW
            )
            .await)?;
            if body["unit"] != "carton" {
                return Ok(Value::Null);
            }
            Ok(json!({
                "unit_cost":"80","unit":"carton","currency_code":"MYR",
                "effective_on":body["price_on"],"basis":"Material per carton"
            }))
        })
    }
}

// Link the fixture only into this walkthrough binary, under the mounted
// module that owns the proof. The server has no built-in override.
inventory::submit! {
    Contribution::new(PORTS,"commerce/sales.sales_line_cost",
        Provenance {module:"commerce/sales",source:file!(),line:line!()},
        &Port {provider:&CartonCost})
}

pub(super) async fn detail(
    db: &mut Db,
    services: &Services,
    scope: &Scope,
    id: i64,
) -> Result<String> {
    let pages = services.get::<PageService<Scope, Error>>("commerce/sales.pages")?;
    Ok(pages
        .0
        .render(PageRequest {
            db,
            operation: "order",
            scope: Some(scope),
            path: &HashMap::from([("id".into(), id.to_string())]),
            query: &HashMap::new(),
            body: &[],
            framed: false,
        })
        .await?
        .html)
}

fn draft_event(product: i64, qty_0: &str, price_0: &str) -> Value {
    json!({
        "type": "draft",
        "form[company_id]": COMPANY.to_string(),
        "form[currency_code]": "MYR",
        "form[price_on]": "2026-01-01",
        "form[line_0_product]": format!("product:{product}"),
        "form[line_0_description]": "Fittings",
        "form[line_0_quantity]": qty_0,
        "form[line_0_unit]": "carton",
        "form[line_0_unit_price]": price_0,
        "form[line_1_product]": format!("product:{product}"),
        "form[line_1_description]": "Fittings",
        "form[line_1_quantity]": "2",
        "form[line_1_unit]": "carton",
        "form[line_1_unit_price]": "54",
    })
}

pub(super) async fn run(
    db: &mut Db,
    services: &Services,
    plans: &Plans,
    manager: &Scope,
    grants: &Grants,
    admin: &Scope,
) -> Result<()> {
    let product = write(
        db,
        plans,
        manager,
        "core.product.create",
        json!({
            "code":"MARGIN","name":"Fittings","kind":"goods","base_unit":"carton"
        }),
    )
    .await?;
    let mut lines = vec![
        json!({"product_id":product["id"],"quantity":"1","unit_price":"108","tax_rate":"8","tax_code":"T8"}),
        json!({"product_id":product["id"],"quantity":"1","unit_price":"54","tax_rate":"8","tax_code":"T8"}),
    ];
    let order = write(
        db,
        plans,
        manager,
        "commerce.sales.order.create",
        json!({
            "company_id":COMPANY,"customer_kind":"company","customer_code":"company_002",
            "currency_code":"MYR","prices_include_tax":true,"lines":lines
        }),
    )
    .await?;
    let id = order["id"].as_i64().ok_or(Error::Invalid)?;
    let html = detail(db, services, manager, id).await?;
    check(html.contains("MYR 20.00 · 20.00% of net sales")
        && !html.contains("25.00% of net sales")
        && html.contains("Loss MYR -30.00 · -60.00% of net sales")
        && html.contains("Document margin · Loss MYR -10.00 · -6.67% of net sales"),
        "a tax-inclusive sale of 108 nets 100, earns 20% on sales (25% on cost), and combines with a loss by amount")?;
    crate::roles::run(db, services, plans, grants, admin, id).await?;
    lines.push(json!({"description":"Installation","quantity":"1","unit":"job","unit_price":"300","tax_rate":"0"}));
    lines[0]["unit_price"] = json!("0");
    let updated = write(
        db,
        plans,
        manager,
        "commerce.sales.order.update",
        json!({
            "company_id":COMPANY,"id":id,"revision":1,"lines":lines
        }),
    )
    .await?;
    let html = detail(db, services, manager, id).await?;
    check(html.contains("Loss MYR -80.00 · No percentage at zero sales")
        && html.contains("No cost without a product")
        && html.contains("Document margin · Cost missing")
        && !updated.to_string().contains("Material per carton"),
        "zero sales still lose the cost, a typed line leaves the total incomplete and cost stays off the record")?;

    for key in [MANAGE, MARGIN_VIEW] {
        grants
            .set_direct(db, admin, manager.user(), key, Some(Direct::Deny))
            .await?;
        let body = detail(db, services, manager, id).await;
        grants
            .set_direct(db, admin, manager.user(), key, None)
            .await?;
        let body = body?;
        let shown = key != MARGIN_VIEW;
        check(
            body.contains("Fittings")
                && body.contains("Material per carton") == shown
                && body.contains("Document margin") == shown,
            "draft cost and margin follow the read grant independently of the right to edit",
        )?;
    }

    let pages = services.get::<PageService<Scope, Error>>("commerce/sales.pages")?;
    let product_id = product["id"].as_i64().ok_or(Error::Invalid)?;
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
            credential: "walkthrough",
            input: LiveInput::Params(&empty),
        })
        .await?;
    for event in [json!({"type": "new"}), json!({"type": "add_line"})] {
        state
            .update(LiveRequest {
                db,
                scope: manager,
                credential: "walkthrough",
                input: LiveInput::Event(&event),
            })
            .await?;
    }
    COST_CALLS.store(0, Ordering::SeqCst);
    let mut view = state
        .update(LiveRequest {
            db,
            scope: manager,
            credential: "walkthrough",
            input: LiveInput::Event(&draft_event(product_id, "1", "108")),
        })
        .await?;
    let first = COST_CALLS.load(Ordering::SeqCst);
    check(
        first == 2 && view.html.matches("Line margin").count() == 2,
        "a new draft asks the cost port once for each distinct line request",
    )?;
    view = state
        .update(LiveRequest {
            db,
            scope: manager,
            credential: "walkthrough",
            input: LiveInput::Event(&draft_event(product_id, "1", "100")),
        })
        .await?;
    let after_price = COST_CALLS.load(Ordering::SeqCst);
    check(
        after_price == first && view.html.contains("Material per carton"),
        "changing a selling price asks the cost port for no unchanged line again",
    )?;
    view = state
        .update(LiveRequest {
            db,
            scope: manager,
            credential: "walkthrough",
            input: LiveInput::Event(&draft_event(product_id, "3", "100")),
        })
        .await?;
    let after_quantity = COST_CALLS.load(Ordering::SeqCst);
    check(
        after_quantity == first + 1 && view.html.contains("Material per carton"),
        "changing one line's quantity asks the cost port for that line only",
    )?;
    Ok(())
}
