//! A counter sale posts an order and its delivered delivery in one step.
use crate::{check, write, COMPANY, TENANT};
use bilibi_agent_api::plans::{PlannedOperation, Plans};
use bilibi_authz::grants::{Direct, Grants};
use bilibi_database::{Db, Result};
use bilibi_tenancy::Scope;
use bilibi_walkthrough_fixture::Checking;
use serde_json::json;

mod clear;

async fn check_reviewed_prices(
    db: &mut Db,
    plans: &Plans,
    checking: &Checking,
    manager: &Scope,
    first_product: i64,
    walk_in_id: i64,
) -> Result<()> {
    let product = write(
        db,
        plans,
        manager,
        "core.product.create",
        json!({"code": "COUNTER-CUP", "name": "Counter cup", "kind": "goods", "base_unit": "piece"}),
    )
    .await?;
    let second_product = product["id"]
        .as_i64()
        .ok_or(bilibi_database::Error::Invalid)?;
    write(
        db,
        plans,
        manager,
        "commerce.sales.price_tier.create",
        json!({
            "company_id": COMPANY,
            "target_kind": "customer",
            "customer_kind": "company",
            "customer_code": "company_002",
            "product_id": second_product,
            "currency_code": "MYR",
            "unit_price": "12.75"
        }),
    )
    .await?;
    let order_count = "SELECT count(*) FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='order'";
    let before: i64 = checking
        .query_one(order_count, &[&TENANT, &COMPANY])
        .await?
        .get(0);
    let mut sale = json!({
        "company_id": COMPANY,
        "customer_kind": "company",
        "customer_code": "company_002",
        "currency_code": "MYR",
        "prices_include_tax": true,
        "lines": [
            {"product_id": first_product, "quantity": "1", "tax_code": "ZERO", "tax_rate": "0"},
            {"product_id": second_product, "quantity": "1", "tax_code": "SST8", "tax_rate": "8"}
        ],
        "expected_lines": [
            {"product_id": first_product, "quantity": "1", "unit_price": "6.25", "tax_code": "ZERO", "tax_rate": "0"},
            {"product_id": second_product, "quantity": "1", "unit_price": "13.75", "tax_code": "SST8", "tax_rate": "8"}
        ],
        "tenders": [{"method": "card", "amount": "20.00"}]
    });
    let post = "commerce.sales.counter_sale.post";
    let repriced = write(db, plans, manager, post, sale.clone()).await;
    sale["expected_lines"][0]["unit_price"] = json!("7.25");
    sale["expected_lines"][1]["unit_price"] = json!("12.75");
    sale["expected_lines"][1]["tax_rate"] = json!("6");
    let changed_tax = write(db, plans, manager, post, sale.clone()).await;
    sale["expected_lines"][1]["tax_rate"] = json!("8.00");
    for field in ["currency_code", "prices_include_tax"] {
        let mut incomplete = sale.clone();
        incomplete.as_object_mut().unwrap().remove(field);
        incomplete["tenders"] = json!([{"method": "card"}]);
        let preview = plans
            .preview(
                db,
                &crate::Held(manager),
                &[PlannedOperation {
                    key: post.into(),
                    input: incomplete.clone(),
                }],
            )
            .await
            .map_err(|_| bilibi_database::Error::Invalid)?;
        check(
            preview["results"][0]["error"]["fields"][field][0].is_string()
                && write(db, plans, manager, post, incomplete).await.is_err(),
            "a reviewed sale with an open card amount requires explicit pricing terms",
        )?;
    }

    let mut stale_walk_in = sale.clone();
    let request = stale_walk_in.as_object_mut().unwrap();
    request.remove("customer_kind");
    request.remove("customer_code");
    stale_walk_in["expected_walk_in"] = json!({"kind": "person", "id": walk_in_id});
    stale_walk_in["lines"][0]["unit_price"] = json!("7.25");
    stale_walk_in["lines"][1]["unit_price"] = json!("12.75");
    let save_walk_in = "commerce.sales.counter_config.save";
    let config = |kind: &str, code: &str| json!({"company_id": COMPANY, "walk_in_customer_kind": kind, "walk_in_customer_code": code});
    write(
        db,
        plans,
        manager,
        save_walk_in,
        config("company", "company_002"),
    )
    .await?;
    let preview = plans
        .preview(
            db,
            &crate::Held(manager),
            &[PlannedOperation {
                key: post.into(),
                input: stale_walk_in.clone(),
            }],
        )
        .await
        .map_err(|_| bilibi_database::Error::Invalid)?;
    let wrong_customer = write(db, plans, manager, post, stale_walk_in).await;
    for implicit in [true, false] {
        let mut unpaid = sale.clone();
        let request = unpaid.as_object_mut().unwrap();
        request.remove("tenders");
        request.remove("expected_lines");
        if implicit {
            request.remove("customer_kind");
            request.remove("customer_code");
        }
        let steps = [PlannedOperation {
            key: post.into(),
            input: unpaid,
        }];
        let review = plans
            .preview(db, &crate::Held(manager), &steps)
            .await
            .map_err(|_| bilibi_database::Error::Invalid)?;
        check(
            review["results"][0]["error"]["fields"]["customer_code"][0].is_string()
                && plans
                    .commit(db, manager, &crate::Held(manager), &steps)
                    .await
                    .is_err(),
            "a walk-in cannot buy on account even when picked explicitly",
        )?;
    }
    write(
        db,
        plans,
        manager,
        save_walk_in,
        config("person", "walk_in"),
    )
    .await?;
    check(
        preview["results"][0]["error"]["fields"]["expected_walk_in"][0].is_string()
            && wrong_customer.is_err(),
        "an unchanged MYR 20 sale cannot post to a replacement walk-in customer",
    )?;

    let after: i64 = checking
        .query_one(order_count, &[&TENANT, &COMPANY])
        .await?
        .get(0);
    check(
        repriced.is_err() && changed_tax.is_err() && before == after,
        "an unchanged MYR 20 payment cannot post unseen line prices or inclusive tax",
    )?;

    let posted = write(db, plans, manager, post, sale).await?;
    let facts = &posted["order"]["facts"];
    check(
        posted["order"]["status"] == "confirmed"
            && facts["total"] == "20.00"
            && facts["lines"][0]["unit_price"] == "7.25"
            && facts["lines"][1]["unit_price"] == "12.75",
        "the reviewed prices post at the same MYR 20 total",
    )
}

pub(crate) async fn run(
    db: &mut Db,
    services: &bilibi_module_registry::Services,
    plans: &Plans,
    checking: &Checking,
    manager: &Scope,
    grants: &Grants,
    admin: &Scope,
) -> Result<()> {
    let customer: i64 = checking
        .query_one(
            "SELECT id FROM companies WHERE tenant_id=$1 AND code='company_002'",
            &[&TENANT],
        )
        .await?
        .get(0);
    let day = "2035-05-19";
    let orders_before: i64 = checking
        .query_one(
            "SELECT count(*) FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='order'",
            &[&TENANT, &COMPANY],
        )
        .await?
        .get(0);
    let posted = write(
        db,
        plans,
        manager,
        "commerce.sales.counter_sale.post",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "price_on": day,
            "lines": [
                {
                    "description": "Counter coffee",
                    "quantity": "2",
                    "unit": "cup",
                    "unit_price": "5.00",
                    "tax_code": "ZERO",
                    "tax_rate": "0"
                }
            ]
        }),
    )
    .await?;
    let order_id = posted["id"].as_i64().unwrap_or_default();
    let delivery_id = posted["delivery"]["id"].as_i64().unwrap_or_default();
    check(
        order_id > 0
            && delivery_id > 0
            && posted["order"]["status"] == "confirmed"
            && posted["delivery"]["record"]["status"] == "delivered",
        "counter sale returns a confirmed order and a delivered delivery",
    )?;
    let order = checking
        .query_one(
            "SELECT status, facts FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind='order'",
            &[&TENANT, &COMPANY, &order_id],
        )
        .await?;
    let facts: serde_json::Value = order.get(1);
    check(
        order.get::<_, String>(0) == "confirmed"
            && facts["customer_id"] == customer
            && facts["payment_summary"] == "On account"
            && facts["reference"] == format!("Counter sale {day}")
            && facts["total"] == "10.00",
        "the order is confirmed for the counter customer with a default reference and the posted total",
    )?;
    let delivery = checking
        .query_one(
            "SELECT status, facts FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind='delivery'",
            &[&TENANT, &COMPANY, &delivery_id],
        )
        .await?;
    let delivery_facts: serde_json::Value = delivery.get(1);
    check(
        delivery.get::<_, String>(0) == "delivered"
            && delivery_facts["order_id"].as_i64() == Some(order_id)
            && delivery_facts["lines"][0]["quantity"] == "2",
        "the delivery is delivered in full against the counter sale order",
    )?;
    let events: i64 = checking
        .query_one(
            "SELECT count(*) FROM base_events WHERE tenant_id=$1 AND name='commerce/sales.order_confirmed' AND subject=$2",
            &[&TENANT, &format!("order:{order_id}")],
        )
        .await?
        .get(0);
    let delivered: i64 = checking
        .query_one(
            "SELECT count(*) FROM base_events WHERE tenant_id=$1 AND name='commerce/sales.delivery_delivered' AND subject=$2",
            &[&TENANT, &format!("delivery:{delivery_id}")],
        )
        .await?
        .get(0);
    check(
        events == 1 && delivered == 1,
        "the counter sale records the confirmation and delivered events stock and invoice consumers follow",
    )?;
    let refused = write(
        db,
        plans,
        manager,
        "commerce.sales.counter_sale.post",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "lines": []
        }),
    )
    .await;
    check(
        refused.is_err(),
        "a counter sale without lines is refused and posts nothing",
    )?;
    let review = plans
        .preview(
            db,
            &crate::Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.counter_sale.post".into(),
                input: json!({
                    "company_id": COMPANY,
                    "customer_kind": "company",
                    "customer_code": "company_002",
                    "currency_code": "MYR",
                    "lines": []
                }),
            }],
        )
        .await
        .map_err(|_| bilibi_database::Error::Invalid)?;
    check(
        review["valid"] == false
            && review["results"][0]["error"]["fields"]["lines"][0]
                .as_str()
                .is_some_and(|message| message.contains("at least one line")),
        "counter sale preview refuses no lines before an agent approves it",
    )?;
    let orders_after: i64 = checking
        .query_one(
            "SELECT count(*) FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='order'",
            &[&TENANT, &COMPANY],
        )
        .await?
        .get(0);
    check(
        orders_after == orders_before + 1,
        "the refused counter sale stored no order",
    )?;

    // Retail counter walk-in default, tax-inclusive shelf pricing, cash change,
    // split tenders, 80 mm receipt path, and 1-tap undo preserving document numbers.
    let retail = write(
        db,
        plans,
        manager,
        "commerce.sales.counter_sale.post",
        json!({
            "company_id": COMPANY,
            "currency_code": "MYR",
            "price_on": day,
            "prices_include_tax": true,
            "expected_walk_in": null,
            "lines": [
                {
                    "description": "Butter croissant",
                    "quantity": "2",
                    "unit": "piece",
                    "unit_price": "12.00",
                    "tax_code": "SST6",
                    "tax_rate": "6"
                },
                {
                    "description": "Sourdough loaf",
                    "quantity": "1",
                    "unit": "loaf",
                    "unit_price": "24.50",
                    "tax_code": "SST8",
                    "tax_rate": "8"
                }
            ],
            "tenders": [
                {
                    "method": "cash",
                    "tendered_amount": "50.00"
                }
            ]
        }),
    )
    .await?;
    let retail_id = retail["id"].as_i64().unwrap_or_default();
    let retail_number = retail["number"].as_str().unwrap_or_default().to_owned();
    let retail_delivery_id = retail["delivery"]["id"].as_i64().unwrap_or_default();
    let retail_facts = &retail["order"]["facts"];
    check(
        retail_id > 0
            && retail["receipt_url"] == format!("/commerce/sales-orders/{retail_id}/receipt.pdf")
            && retail_facts["customer_kind"] == "person"
            && retail_facts["customer_code"] == "walk_in"
            && retail_facts["customer_name"] == "Walk-in customer"
            && retail_facts["prices_include_tax"] == true
            && retail_facts["lines"][0]["subtotal"] == "22.64"
            && retail_facts["lines"][0]["tax_total"] == "1.36"
            && retail_facts["lines"][0]["total"] == "24.00"
            && retail_facts["lines"][1]["subtotal"] == "22.69"
            && retail_facts["lines"][1]["tax_total"] == "1.81"
            && retail_facts["lines"][1]["total"] == "24.50"
            && retail_facts["subtotal"] == "45.33"
            && retail_facts["tax_total"] == "3.17"
            && retail_facts["total"] == "48.50"
            && retail_facts["paid_total"] == "48.50"
            && retail["change_due"] == "1.50",
        "walk-in counter sale resolves Walk-in customer, exact tax-inclusive line math and cash change due",
    )?;
    let walk_in_id = retail_facts["customer_id"].as_i64().unwrap_or_default();

    let posted_event: serde_json::Value = checking
        .query_one(
            "SELECT payload FROM base_events WHERE tenant_id=$1 AND name='commerce/sales.counter_sale_posted' AND subject=$2",
            &[&TENANT, &format!("order:{retail_id}")],
        )
        .await?
        .get(0);
    check(
        posted_event["total"] == "48.50"
            && posted_event["change_due"] == "1.50"
            && posted_event["tenders"][0]["method"] == "cash"
            && posted_event["tenders"][0]["amount"] == "48.50"
            && posted_event["tenders"][0]["tendered_amount"] == "50.00"
            && posted_event["tenders"][0]["change_amount"] == "1.50",
        "counter_sale_posted event records exact totals, tender amounts and cash change",
    )?;

    // Split payment reuses the same walk-in person without creating duplicates.
    let split = write(
        db,
        plans,
        manager,
        "commerce.sales.counter_sale.post",
        json!({
            "company_id": COMPANY,
            "currency_code": "MYR",
            "price_on": day,
            "prices_include_tax": true,
            "lines": [
                {
                    "description": "Almond danish",
                    "quantity": "2",
                    "unit": "piece",
                    "unit_price": "12.25",
                    "tax_code": "SST8",
                    "tax_rate": "8"
                }
            ],
            "tenders": [
                { "method": "cash", "amount": "10.00" },
                { "method": "qr", "amount": "14.50", "reference": "DUITNOW-901" }
            ]
        }),
    )
    .await?;
    check(
        split["order"]["facts"]["customer_id"].as_i64() == Some(walk_in_id)
            && split["order"]["facts"]["payment_summary"] == "Cash + QR"
            && split["change_due"] == "0.00",
        "split cash + QR counter sale reuses the company walk-in customer",
    )?;

    let split_return = write(
        db,
        plans,
        manager,
        "commerce.sales.return.create",
        json!({"company_id": COMPANY, "order_id": split["id"]}),
    )
    .await?;
    let receive_input = json!({
        "company_id": COMPANY,
        "id": split_return["id"],
        "revision": 1,
        "status": "received",
    });
    let retail_order_number = retail_number
        .parse::<i64>()
        .map_err(|_| bilibi_database::Error::Invalid)?;
    let protected_writes = [
        PlannedOperation {
            key: "commerce.sales.counter_sale.undo".into(),
            input: json!({"company_id": COMPANY, "id": retail_id}),
        },
        PlannedOperation {
            key: "commerce.sales.return.create".into(),
            input: json!({"company_id": COMPANY, "order_id": retail_id}),
        },
        PlannedOperation {
            key: "commerce.sales.return.create".into(),
            input: json!({"company_id": COMPANY, "order_number": retail_order_number}),
        },
        PlannedOperation {
            key: "commerce.sales.return.transition".into(),
            input: receive_input.clone(),
        },
        PlannedOperation {
            key: "commerce.sales.return.transition".into(),
            input: json!({
                "company_id": COMPANY,
                "number": split_return["number"],
                "revision": 1,
                "status": "received",
            }),
        },
        PlannedOperation {
            key: "commerce.sales.return.transition".into(),
            input: json!({
                "company_id": COMPANY,
                "id": split_return["id"],
                "revision": 99,
                "status": "received",
            }),
        },
        PlannedOperation {
            key: "commerce.sales.return.transition".into(),
            input: json!({
                "company_id": COMPANY,
                "id": split_return["id"],
                "revision": 1,
                "status": "cancelled",
                "reason": "Wrong return quantities",
            }),
        },
    ];
    for (key, operations) in [
        ("commerce.sales.returns.manage", &protected_writes[..]),
        ("commerce.sales.counter.reverse", &protected_writes[..1]),
    ] {
        grants
            .set_direct(db, admin, manager.user(), key, Some(Direct::Deny))
            .await?;
        let mut unexpected = Vec::new();
        for operation in operations {
            let step = std::slice::from_ref(operation);
            let preview = plans.preview(db, &crate::Held(manager), step).await;
            let commit = plans.commit(db, manager, &crate::Held(manager), step).await;
            if !matches!(preview, Ok(v) if v["results"][0]["error"]["code"] == "missing_capability")
                || !matches!(commit, Err(bilibi_agent_api::Error::PlanRejected(v))
                    if v[0]["error"]["code"] == "missing_capability")
            {
                unexpected.push(operation.key.as_str());
            }
        }
        grants
            .set_direct(db, admin, manager.user(), key, None)
            .await?;
        check(
            unexpected.is_empty(),
            &format!(
                "counter sale Undo and return preview and commit require {key}: {unexpected:?}"
            ),
        )?;
    }
    let received = write(
        db,
        plans,
        manager,
        "commerce.sales.return.transition",
        receive_input,
    )
    .await?;
    check(
        received["record"]["status"] == "received",
        "a returns clerk can receive a draft counter sale return",
    )?;

    let retail_return = write(
        db,
        plans,
        manager,
        "commerce.sales.return.create",
        json!({"company_id": COMPANY, "order_id": retail_id}),
    )
    .await?;
    let cancel = [PlannedOperation {
        key: "commerce.sales.return.transition".into(),
        input: json!({
            "company_id": COMPANY,
            "number": retail_return["number"],
            "revision": 1,
            "status": "cancelled",
            "reason": "Use counter sale Undo instead",
        }),
    }];
    grants
        .set_direct(
            db,
            admin,
            manager.user(),
            "commerce.sales.confirm",
            Some(Direct::Deny),
        )
        .await?;
    let preview = plans.preview(db, &crate::Held(manager), &cancel).await;
    let commit = plans
        .commit(db, manager, &crate::Held(manager), &cancel)
        .await;
    grants
        .set_direct(db, admin, manager.user(), "commerce.sales.confirm", None)
        .await?;
    check(
        matches!(preview, Ok(v) if v["valid"] == true)
            && matches!(commit, Ok(v)
                if v["results"][0]["result"]["result"]["record"]["status"] == "cancelled"),
        "a returns clerk can cancel a draft without confirmation authority",
    )?;

    // One-tap undo reverses stock (via received sales return) and money (via counter_sale_undone)
    // while keeping order, delivery and return numbers in history.
    let undone = write(
        db,
        plans,
        manager,
        "commerce.sales.counter_sale.undo",
        json!({
            "company_id": COMPANY,
            "id": retail_id,
        }),
    )
    .await?;
    let return_id = undone["return"]["id"].as_i64().unwrap_or_default();
    let return_number = undone["return"]["number"].as_str().unwrap_or_default();
    let return_facts = &undone["return"]["record"]["facts"];
    let original_tenders = &undone["original_tenders"];
    check(
        original_tenders
            .as_array()
            .is_some_and(|items| items.len() == 1)
            && original_tenders[0]["method"] == "cash"
            && original_tenders[0]["amount"] == "48.50"
            && original_tenders[0]["tendered_amount"] == "50.00"
            && original_tenders[0]["change_amount"] == "1.50",
        "Undo reports the original MYR 50.00 cash tender with MYR 48.50 applied and MYR 1.50 change",
    )?;
    check(
        undone["undone"] == true
            && undone["currency_code"] == "MYR"
            && undone.get("tenders_reversed").is_none()
            && return_id > 0
            && !return_number.is_empty()
            && undone["return"]["record"]["status"] == "received"
            && return_facts["subtotal"] == "45.33"
            && return_facts["tax_total"] == "3.17"
            && return_facts["total"] == "48.50",
        "one-tap counter undo creates and receives a full sales return with exact cent-for-cent tax-inclusive reversal",
    )?;

    let kept_docs = checking
        .query_one(
            "SELECT number::text, undone_return_id, \
                    (SELECT count(*) FROM commerce_sales_documents d WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$4 AND d.kind='delivery') \
             FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind='order'",
            &[&TENANT, &COMPANY, &retail_id, &retail_delivery_id],
        )
        .await?;
    check(
        kept_docs.get::<_, String>(0) == retail_number
            && kept_docs.get::<_, Option<i64>>(1) == Some(return_id)
            && kept_docs.get::<_, i64>(2) == 1,
        "undo preserves the original order, delivery and return numbers in history",
    )?;

    let return_events: i64 = checking
        .query_one(
            "SELECT count(*) FROM base_events WHERE tenant_id=$1 AND name='commerce/sales.return_received' AND subject=$2",
            &[&TENANT, &format!("return:{return_id}")],
        )
        .await?
        .get(0);
    let undone_event: serde_json::Value = checking
        .query_one(
            "SELECT payload FROM base_events WHERE tenant_id=$1 AND name='commerce/sales.counter_sale_undone' AND subject=$2",
            &[&TENANT, &format!("order:{retail_id}")],
        )
        .await?
        .get(0);
    check(
        return_events == 2
            && undone_event["return_id"].as_i64() == Some(return_id)
            && undone_event["total"] == "48.50"
            && undone_event["tenders"][0]["amount"] == "48.50",
        "undo records both return_received per line (stock) and counter_sale_undone (money)",
    )?;

    let double_undo = write(
        db,
        plans,
        manager,
        "commerce.sales.counter_sale.undo",
        json!({
            "company_id": COMPANY,
            "id": retail_id,
        }),
    )
    .await;
    check(
        double_undo.is_err(),
        "a counter sale that was already undone refuses a second undo",
    )?;

    for (name, subject) in [
        (
            "commerce/sales.order_confirmed",
            format!("order:{retail_id}"),
        ),
        (
            "commerce/sales.order_status_changed",
            format!("order:{retail_id}"),
        ),
        (
            "commerce/sales.return_received",
            format!("return:{return_id}"),
        ),
    ] {
        let version: i64 = checking
            .query_one(
                "SELECT min(version)::bigint FROM base_events WHERE tenant_id=$1 AND name=$2 AND subject=$3",
                &[&TENANT, &name, &subject],
            )
            .await?
            .get(0);
        check(
            version == 2,
            &format!("{name} is published at version 2 for tax-inclusive line prices"),
        )?;
    }

    let undone_revision: i64 = checking
        .query_one(
            "SELECT revision FROM commerce_sales_documents WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &retail_id],
        )
        .await?
        .get(0);
    let invoice = plans
        .preview(
            db,
            &crate::Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.document.invoice".into(),
                input: json!({"company_id": COMPANY, "id": retail_id, "revision": undone_revision, "kind": "order"}),
            }],
        )
        .await
        .map_err(|_| bilibi_database::Error::Invalid)?;
    check(
        invoice["results"][0]["error"]["fields"]["status"][0]
            .as_str()
            .is_some_and(|message| message.contains("undone counter sale")),
        "an undone counter sale cannot be invoiced",
    )?;

    let forged = write(
        db,
        plans,
        manager,
        "commerce.sales.counter_sale.post",
        json!({
            "company_id": COMPANY,
            "currency_code": "MYR",
            "lines": [{"description": "Tea", "quantity": "1", "unit": "cup", "unit_price": "3.00"}],
            "_resolved_tenders": {
                "items": [{"method": "cash", "amount": "1.00"}],
                "paid_total": "1.00",
                "summary": "Cash"
            }
        }),
    )
    .await;
    check(
        forged.is_err(),
        "caller-supplied resolved tenders are refused",
    )?;

    let product = write(
        db,
        plans,
        manager,
        "core.product.create",
        json!({"code": "COUNTER-TIER", "name": "Counter tier bun", "kind": "goods", "base_unit": "piece"}),
    )
    .await?;
    let product_id = product["id"].as_i64().unwrap_or_default();
    write(
        db,
        plans,
        manager,
        "commerce.sales.price_tier.create",
        json!({
            "company_id": COMPANY,
            "target_kind": "customer",
            "customer_kind": "company",
            "customer_code": "company_002",
            "product_id": product_id,
            "currency_code": "MYR",
            "unit_price": "7.25"
        }),
    )
    .await?;
    let tiered = write(
        db,
        plans,
        manager,
        "commerce.sales.counter_sale.post",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "lines": [{"product_id": product_id, "quantity": "2", "tax_code": "ZERO", "tax_rate": "0"}],
            "tenders": [
                {"method": "card", "amount": "10.00"},
                {"method": "qr", "amount": "4.50"}
            ]
        }),
    )
    .await?;
    check(
        tiered["order"]["facts"]["total"] == "14.50"
            && tiered["order"]["facts"]["payment_summary"] == "Card + QR",
        "a named customer's counter sale takes their price tier and splits across card and QR",
    )?;

    check_reviewed_prices(db, plans, checking, manager, product_id, walk_in_id).await?;

    write(
        db,
        plans,
        manager,
        "commerce.sales.price_tier.create",
        json!({
            "company_id": COMPANY,
            "target_kind": "customer",
            "customer_kind": "person",
            "customer_code": "walk_in",
            "product_id": product_id,
            "currency_code": "MYR",
            "unit_price": "6.00"
        }),
    )
    .await?;
    clear::run(
        db, services, checking, manager, customer, product_id, walk_in_id,
    )
    .await?;
    let walk_in_sale = |amount: &str| {
        json!({
            "company_id": COMPANY,
            "currency_code": "MYR",
            "lines": [{"product_id": product_id, "quantity": "1", "tax_code": "ZERO", "tax_rate": "0"}],
            "tenders": [{"method": "card", "amount": amount}]
        })
    };
    let mut double_cash = walk_in_sale("6.00");
    double_cash["tenders"] = json!([
        {"method": "cash", "amount": "4.00", "tendered_amount": "6.00"},
        {"method": "cash", "amount": "2.00"}
    ]);
    let preview = plans
        .preview(
            db,
            &crate::Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.counter_sale.post".into(),
                input: double_cash.clone(),
            }],
        )
        .await
        .map_err(|_| bilibi_database::Error::Invalid)?;
    check(
        preview["results"][0]["error"]["fields"]["tenders"][0]
            == "Combine the cash into one payment."
            && write(
                db,
                plans,
                manager,
                "commerce.sales.counter_sale.post",
                double_cash,
            )
            .await
            .is_err(),
        "cash entered twice cannot turn exact payment into extra change",
    )?;
    let walk_in_tiered = write(
        db,
        plans,
        manager,
        "commerce.sales.counter_sale.post",
        walk_in_sale("6.00"),
    )
    .await?;
    check(
        walk_in_tiered["order"]["facts"]["customer_id"].as_i64() == Some(walk_in_id)
            && walk_in_tiered["order"]["facts"]["total"] == "6.00",
        "a sale with no chosen customer takes the walk-in customer's price tier",
    )?;

    let mismatched = plans
        .preview(
            db,
            &crate::Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.counter_sale.post".into(),
                input: walk_in_sale("7.25"),
            }],
        )
        .await
        .map_err(|_| bilibi_database::Error::Invalid)?;
    check(
        mismatched["valid"] == false
            && mismatched["results"][0]["error"]["fields"]["tenders"][0].is_string(),
        "a tender amount that differs from the resolved total is refused",
    )?;

    checking
        .execute(
            "UPDATE persons SET retired_at=now() WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &walk_in_id],
        )
        .await?;
    let unavailable = plans
        .preview(
            db,
            &crate::Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.counter_sale.post".into(),
                input: walk_in_sale("6.00"),
            }],
        )
        .await
        .map_err(|_| bilibi_database::Error::Invalid)?;
    let refused_post = write(
        db,
        plans,
        manager,
        "commerce.sales.counter_sale.post",
        walk_in_sale("6.00"),
    )
    .await;
    let walk_ins: i64 = checking
        .query_one(
            "SELECT count(*) FROM persons WHERE tenant_id=$1 AND name='Walk-in customer'",
            &[&TENANT],
        )
        .await?
        .get(0);
    let kept: i64 = checking
        .query_one(
            "SELECT walk_in_customer_id FROM commerce_sales_counter_configs WHERE tenant_id=$1 AND company_id=$2",
            &[&TENANT, &COMPANY],
        )
        .await?
        .get(0);
    check(
        unavailable["results"][0]["error"]["fields"]["customer_code"][0].is_string()
            && refused_post.is_err()
            && walk_ins == 1
            && kept == walk_in_id,
        "a retired walk-in customer refuses the sale without creating or configuring another",
    )?;
    checking
        .execute(
            "UPDATE persons SET retired_at=NULL WHERE tenant_id=$1 AND id=$2",
            &[&TENANT, &walk_in_id],
        )
        .await?;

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
            "lines": [{"description": "Jam", "quantity": "1", "unit": "jar", "unit_price": "12.00", "tax_code": "SST6", "tax_rate": "6"}]
        }),
    )
    .await?;
    let flipped = write(
        db,
        plans,
        manager,
        "commerce.sales.order.update",
        json!({
            "company_id": COMPANY,
            "id": draft["id"],
            "revision": draft["record"]["revision"],
            "prices_include_tax": true
        }),
    )
    .await?;
    let flipped_facts = &flipped["record"]["facts"];
    check(
        flipped_facts["prices_include_tax"] == true
            && flipped_facts["lines"][0]["price_includes_tax"] == true
            && flipped_facts["lines"][0]["subtotal"] == "11.32"
            && flipped_facts["lines"][0]["tax_total"] == "0.68"
            && flipped_facts["total"] == "12.00",
        "changing only prices_include_tax recalculates the existing lines",
    )?;
    Ok(())
}
