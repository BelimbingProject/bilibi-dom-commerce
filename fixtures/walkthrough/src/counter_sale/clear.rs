//! Clear one customer's sale and sell the same product to a walk-in.
use crate::{check, COMPANY, TENANT};
use bilibi_agent_api::page::PageContracts;
use bilibi_database::{page_write, Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, LiveState, PageRequest, PageService};
use bilibi_walkthrough_fixture::Checking;
use serde_json::{json, Value};
use std::collections::HashMap;

fn tax_switch(html: &str, on: bool) -> bool {
    html.split_once(r#"id="counter-prices-include-tax""#)
        .and_then(|(_, button)| button.split_once('>'))
        .is_some_and(|(attrs, _)| attrs.contains(&format!(r#"aria-checked="{on}""#)))
}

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
    let mut abandoned = String::new();
    for action in [
        "counter_clear_basket",
        "counter_dec_line",
        "counter_remove_line",
    ] {
        let mut html = String::new();
        for event in [
            json!({"type":"counter_company", "form[company_id]":COMPANY.to_string()}),
            json!({"type":"counter_search", "form[product_search]":"Counter tier bun"}),
            tap.clone(),
            json!({"type":"counter_toggle_tax"}),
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
            html.contains("7.25 MYR")
                && html.contains("abandoned-order")
                && html.contains("old-card"),
            "the named buyer has a tier price and both references",
        )?;
        check(
            tax_switch(&html, true),
            "the tax override stays on during this sale",
        )?;
        abandoned = payment_version(&html)?.to_owned();
        let key = html
            .split_once(r#"id="counter-line-"#)
            .and_then(|(_, tail)| tail.split_once('"'))
            .map(|(key, _)| key)
            .ok_or(Error::Invalid)?;
        let clear = match action {
            "counter_dec_line" => json!({"type":action, "key":key}),
            "counter_remove_line" => json!({"type":action, "line":key}),
            _ => json!({"type":action}),
        };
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
            "Emptying the basket immediately returns the shelf to the walk-in price",
        )?;
        check(
            tax_switch(&empty, false),
            "Emptying the basket restores the company tax setting",
        )?;
    }
    state
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Event(&json!({"type":"counter_toggle_tax"})),
        })
        .await?;
    let next = state
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Event(
                &json!({"type":"counter_scan","form[product_search]":"COUNTER-TIER"}),
            ),
        })
        .await?
        .html;
    check(
        next.contains("counter-pay-card")
            && !next.contains(r#"value="COUNTER-TIER""#)
            && !next.contains("counter-customer-chosen")
            && !next.contains("abandoned-order")
            && !next.contains("old-card"),
        "adding the same product starts with no chosen customer or old references",
    )?;

    for (method, change) in [("cash", false), ("card", true), ("", false)] {
        let draft = json!({
            "type":"counter_draft",
            "form[first_method]":"cash", "form[split_method]":method,
            "form[split_amount]": if method.is_empty() { "" } else { "2.00" },
            "form[cash_received]": if method.is_empty() { "" } else { "6.00" },
        });
        let preview = state
            .update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Event(&draft),
            })
            .await?;
        check(
            preview.html.contains("counter-change-due") == change,
            "only a real cash and card split shows change for the second amount",
        )?;
    }
    for version in [abandoned.as_str(), payment_version(&next)?] {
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
                tax_switch(&result.html, false),
                "payment restores the company tax setting",
            )?;
            check(
                result
                    .html
                    .contains(r#"id="counter-last-receipt" target="_blank""#)
                    && result.html.contains("counter-today-MYR"),
                "the receipt opens separately and the cashier can check today's takings",
            )?;
        }
    }
    let order = checking.query_one(
        "SELECT facts, id FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='order' ORDER BY id DESC LIMIT 1",
        &[&TENANT, &COMPANY],
    ).await?;
    let facts: Value = order.get(0);
    let id: i64 = order.get(1);
    for stale in [
        format!("{COMPANY}:{}", id - 1),
        format!("2:{id}"),
        String::new(),
    ] {
        let event = json!({"type":"counter_undo", "sale":stale, "form[undo_reason]":"Wrong sale"});
        let result = page_write::during(
            page_write::Event {
                service: "commerce/sales.pages",
                name: "counter_undo".into(),
                permit: contracts.permit("commerce/sales.pages", "counter_undo"),
            },
            state.update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Event(&event),
            }),
        )
        .await?;
        check(
            result
                .html
                .contains(&format!(r#"name="sale" value="{COMPANY}:{id}""#))
                && result.html.contains("Open the sale you meant to undo"),
            "a queued Undo cannot reverse a different sale or a different company's order",
        )?;
    }
    check(
        facts["prices_include_tax"] == true
            && facts["customer_id"] == walk_in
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
    )?;
    check_cash_undo_wording(
        db,
        scope,
        credential,
        state.as_mut(),
        &contracts,
        checking,
        product,
    )
    .await?;
    let (cash_order_id, on_account_order_id) = typed_orders(
        db,
        scope,
        credential,
        state.as_mut(),
        &contracts,
        checking,
        customer,
    )
    .await?;
    for (order_id, expected, label) in [
        (
            cash_order_id,
            "Return recorded. Give back 10.60 MYR in cash.",
            "undoing a cash sale from the order page tells the cashier how much cash to give back",
        ),
        (
            on_account_order_id,
            "Return recorded. Check how the customer paid before refunding.",
            "undoing an on-account sale from the order page asks the cashier to check how the customer paid",
        ),
    ] {
        let path = HashMap::from([("id".into(), order_id.to_string())]);
        let empty_query = HashMap::new();
        let mut order_state = pages
            .0
            .mount(PageRequest {
                db,
                operation: "order",
                scope: Some(scope),
                path: &path,
                query: &empty_query,
                body: &[],
                framed: false,
            })
            .await?
            .ok_or(Error::Internal)?;
        order_state
            .update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Params(&empty_query),
            })
            .await?;
        let sale = format!("{COMPANY}:{order_id}");
        let asked = order_state
            .update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Event(&json!({"type":"ask_counter_undo", "sale":sale})),
            })
            .await?;
        check(
            asked.html.contains("counter-undo-confirmation"),
            "Undo sale asks before reversing the order",
        )?;
        let order_undo = json!({"type":"undo_counter_sale", "sale":sale});
        let undone_order = page_write::during(
            page_write::Event {
                service: "commerce/sales.pages",
                name: "undo_counter_sale".into(),
                permit: contracts.permit("commerce/sales.pages", "undo_counter_sale"),
            },
            order_state.update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Event(&order_undo),
            }),
        )
        .await?;
        check(undone_order.html.contains(expected), label)?;
    }
    Ok(())
}

async fn check_cash_undo_wording(
    db: &mut Db,
    scope: &Scope,
    credential: &str,
    state: &mut dyn LiveState<Scope, Error>,
    contracts: &PageContracts,
    checking: &Checking,
    product: i64,
) -> Result<()> {
    let tap = json!({"type":"counter_tap_product", "key":product.to_string()});
    let cases = [
        (
            "cash",
            json!({"type":"counter_draft", "form[cash_received]":"10.00"}),
            "Return recorded. Give back 6.00 MYR in cash.",
            "undoing a cash sale with change tells the cashier the exact cash to give back",
        ),
        (
            "split",
            json!({
                "type":"counter_draft",
                "form[first_method]":"cash",
                "form[split_method]":"card",
                "form[split_amount]":"2.00",
                "form[cash_received]":"10.00",
            }),
            "Return recorded. Give back 4.00 MYR in cash and refund 2.00 MYR at the card terminal.",
            "undoing a split cash and card sale names both the cash to give back and the card refund",
        ),
        (
            "split",
            json!({
                "type":"counter_draft",
                "form[first_method]":"cash",
                "form[split_method]":"qr",
                "form[split_amount]":"2.00",
            }),
            "Return recorded. Give back 4.00 MYR in cash and refund 2.00 MYR through the QR provider.",
            "undoing a split cash and QR sale names both the cash to give back and the QR refund",
        ),
        (
            "card",
            json!({"type":"counter_draft"}),
            "Return recorded. Refund 6.00 MYR at the card terminal.",
            "undoing a card sale names the card refund amount",
        ),
        (
            "qr",
            json!({"type":"counter_draft"}),
            "Return recorded. Refund 6.00 MYR through the QR provider.",
            "undoing a QR sale names the QR refund amount",
        ),
    ];
    for (pay_key, draft, expected, label) in cases {
        state
            .update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Event(&tap),
            })
            .await?;
        let drafted = state
            .update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Event(&draft),
            })
            .await?;
        let version = payment_version(&drafted.html)?.to_owned();
        let pay = json!({"type":"counter_pay", "version":version, "key":pay_key});
        let paid = page_write::during(
            page_write::Event {
                service: "commerce/sales.pages",
                name: "counter_pay".into(),
                permit: contracts.permit("commerce/sales.pages", "counter_pay"),
            },
            state.update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Event(&pay),
            }),
        )
        .await?;
        check(
            paid.html.contains("counter-last-undo"),
            "the posted counter sale offers Undo",
        )?;
        let id: i64 = checking
            .query_one(
                "SELECT id FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='order' ORDER BY id DESC LIMIT 1",
                &[&TENANT, &COMPANY],
            )
            .await?
            .get(0);
        let sale = format!("{COMPANY}:{id}");
        let asked = state
            .update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Event(&json!({"type":"ask_counter_undo", "sale":sale})),
            })
            .await?;
        check(
            asked.html.contains("counter-undo-confirmation"),
            "Undo sale asks before reversing the last sale",
        )?;
        let undo = json!({"type":"counter_undo", "sale":sale});
        let undone = page_write::during(
            page_write::Event {
                service: "commerce/sales.pages",
                name: "counter_undo".into(),
                permit: contracts.permit("commerce/sales.pages", "counter_undo"),
            },
            state.update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Event(&undo),
            }),
        )
        .await?;
        check(
            undone.html.contains(expected) && !undone.html.contains("10.00 MYR in cash"),
            label,
        )?;
    }
    Ok(())
}

async fn typed_orders(
    db: &mut Db,
    scope: &Scope,
    credential: &str,
    state: &mut dyn LiveState<Scope, Error>,
    contracts: &PageContracts,
    checking: &Checking,
    customer: i64,
) -> Result<(i64, i64)> {
    let mut cash_order_id = None;
    let mut on_account_order_id = None;
    state
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Params(&HashMap::from([("company".into(), COMPANY.to_string())])),
        })
        .await?;
    for method in ["cash", "card", "qr", "on_account"] {
        state
            .update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Event(&json!({"type":"new"})),
            })
            .await?;
        let mut form = json!({
            "type":"draft", "form[company_id]":COMPANY.to_string(), "form[currency_code]":"MYR",
            "form[line_0_description]":"Tea", "form[line_0_unit]":"cup",
            "form[line_0_quantity]":"2", "form[line_0_unit_price]":"5.00",
            "form[line_0_tax_code]":"SST6", "form[line_0_tax_rate]":"6"
        });
        let on_account = method == "on_account";
        if on_account {
            form["form[customer]"] = json!(format!("company:{customer}"));
        }
        let html = state
            .update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Event(&form),
            })
            .await?
            .html;
        check(
            html.contains("Post counter sale · 10.60 MYR")
                && !html.contains("Document margin · Incomplete")
                && html.contains(&format!(r#"value="counter_{method}""#))
                && html.contains(r#"value="counter_on_account""#) == on_account,
            "typed sale shows the total and only offers credit to a named customer",
        )?;
        form["type"] = json!("create_order");
        form["intent"] = json!(format!("counter_{method}"));
        let response = page_write::during(
            page_write::Event {
                service: "commerce/sales.pages",
                name: "create_order".into(),
                permit: contracts.permit("commerce/sales.pages", "create_order"),
            },
            state.update(LiveRequest {
                db,
                scope,
                credential,
                input: LiveInput::Event(&form),
            }),
        )
        .await?;
        let id = response
            .redirect
            .as_deref()
            .and_then(|url| url.rsplit('/').next())
            .ok_or(Error::Invalid)?;
        if method == "cash" {
            cash_order_id = id.parse::<i64>().ok();
        } else if on_account {
            on_account_order_id = id.parse::<i64>().ok();
        }
        let sale: Value = checking.query_one(
            "SELECT payload FROM base_events WHERE tenant_id=$1 AND name='commerce/sales.counter_sale_posted' AND subject=$2",
            &[&TENANT, &format!("order:{id}")],
        ).await?.get(0);
        check(
            if on_account {
                sale["customer_id"] == customer && sale["tenders"] == json!([])
            } else {
                sale["tenders"][0]["method"] == method
                    && sale["tenders"][0]["amount"] == "10.60"
                    && sale["paid_total"] == sale["total"]
            },
            &format!("the typed order records the chosen payment: {method}"),
        )?;
    }
    Ok((
        cash_order_id.ok_or(Error::Invalid)?,
        on_account_order_id.ok_or(Error::Invalid)?,
    ))
}
