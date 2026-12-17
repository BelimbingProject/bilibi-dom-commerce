//! Agent operation `creates` metadata, actionable transition errors, and the
//! quote-to-invoice workflow guide.
use crate::{check, Held, COMPANY, TENANT};
use bilibi_agent_api::{
    plans::{PlannedOperation, Plans},
    Registry,
};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

fn status_error(preview: &Value) -> &str {
    preview["results"][0]["error"]["fields"]["status"][0]
        .as_str()
        .unwrap_or("")
}

async fn assert_created_identity(
    db: &mut Db,
    registry: &Registry,
    manager: &Scope,
    kind: &str,
    entry: &Value,
) -> Result<i64> {
    let expected_kind = format!("commerce.sales.{kind}");
    let result = &entry["result"]["result"];
    let id = result
        .pointer("/id")
        .and_then(Value::as_i64)
        .ok_or(Error::Invalid)?;
    let number = result["number"].as_str().ok_or(Error::Invalid)?;
    check(
        entry["created"] == json!({"kind": expected_kind, "id_pointer": "/id"})
            && id > 0
            && !number.is_empty()
            && id.to_string() != number
            && result["record"]["id"].as_i64() == Some(id)
            && result["record"]["number"].as_str() == Some(number)
            && result["record"]["code"].as_str() == Some(number),
        &format!(
            "committing {kind}.create returns distinct id ({id}) and user-facing number (#{number}) with created metadata"
        ),
    )?;
    let got = registry
        .read(
            db,
            manager,
            &format!("commerce.sales.{kind}.get"),
            &json!({"company_id": COMPANY, "id": id}),
        )
        .await
        .map_err(|error| {
            eprintln!("FAILED: {kind}.get after create: {error:?}");
            Error::Invalid
        })?;
    let read = &got["result"];
    check(
        read["id"].as_i64() == Some(id)
            && read["number"].as_str() == Some(number)
            && read["code"].as_str() == Some(number),
        &format!("{kind}.get returns the same id ({id}) and number (#{number}) as {kind}.create"),
    )?;
    Ok(id)
}

pub(crate) async fn run(
    db: &mut Db,
    registry: &Registry,
    plans: &Plans,
    checking: &bilibi_walkthrough_fixture::Checking,
    manager: &Scope,
) -> Result<()> {
    // 1. `describe` exposes `creates` on all four document create operations
    //    and `null` on updates and transitions.
    {
        let client = db.get().await?;
        for (key, expected_kind) in [
            (
                "commerce.sales.quotation.create",
                "commerce.sales.quotation",
            ),
            (
                "commerce.sales.quotation.duplicate",
                "commerce.sales.quotation",
            ),
            ("commerce.sales.order.create", "commerce.sales.order"),
            ("commerce.sales.delivery.create", "commerce.sales.delivery"),
            ("commerce.sales.return.create", "commerce.sales.return"),
        ] {
            let described = registry
                .describe(&**client, manager, key)
                .await
                .map_err(|error| {
                    eprintln!("FAILED: describe {key}: {error:?}");
                    Error::Invalid
                })?;
            check(
                described["creates"] == json!({"kind": expected_kind, "id_pointer": "/id"})
                    && described["output"]["properties"]["id"]["type"] == "integer"
                    && described["output"]["properties"]["number"]["type"] == "string",
                &format!("describe {key} reports creates kind {expected_kind} and output schema with id + number"),
            )?;
        }
        for key in [
            "commerce.sales.quotation.update",
            "commerce.sales.quotation.patch_lines",
            "commerce.sales.quotation.transition",
            "commerce.sales.order.update",
            "commerce.sales.order.patch_lines",
            "commerce.sales.order.transition",
            "commerce.sales.delivery.transition",
            "commerce.sales.return.transition",
        ] {
            let described = registry
                .describe(&**client, manager, key)
                .await
                .map_err(|error| {
                    eprintln!("FAILED: describe {key}: {error:?}");
                    Error::Invalid
                })?;
            check(
                described["creates"].is_null(),
                &format!("describe {key} reports creates: null"),
            )?;
        }
        let guide = registry
            .guide(&**client, manager, "commerce.sales.quotation")
            .await
            .map_err(|error| {
                eprintln!("FAILED: guide commerce.sales.quotation: {error:?}");
                Error::Invalid
            })?;
        let body = guide["body"].as_str().unwrap_or("");
        check(
            body.contains("cannot be converted straight into an invoice")
                && body.contains("sales order")
                && body.contains("delivery")
                && body.contains("Finance receivables")
                && body.contains("finance.receivables.sales_order.invoice"),
            "quotation guide explains quote -> order -> Finance invoice, direct order invoicing, and the optional delivery path",
        )?;
    }
    db.release();

    // 2. Previewing quotation.create leaves number null until commit; committing
    //    quotation.create, order.create, delivery.create, and return.create returns
    //    both internal id and user-facing number alongside `created` metadata.
    let quote_input = json!({
        "company_id": COMPANY,
        "customer_kind": "company",
        "customer_code": "company_002",
        "currency_code": "MYR",
        "valid_until": "2999-12-31",
        "reference": "CREATES-PROOF-Q",
        "lines": [{
            "description": "Contract Proof Item",
            "quantity": "2",
            "unit": "pcs",
            "unit_price": "15.00",
            "tax_code": "ZERO",
            "tax_rate": "0"
        }]
    });
    let quote_preview = plans
        .preview(
            db,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.quotation.create".into(),
                input: quote_input.clone(),
            }],
        )
        .await
        .map_err(|error| {
            eprintln!("FAILED: quotation.create preview: {error:?}");
            Error::Invalid
        })?;
    check(
        quote_preview["valid"] == true
            && quote_preview["results"][0]["preview"]["result"]["number"].is_null(),
        "previewing quotation.create reports number: null before commit allocates it",
    )?;
    let quote_commit = plans
        .commit(
            db,
            manager,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.quotation.create".into(),
                input: quote_input,
            }],
        )
        .await
        .map_err(|error| {
            eprintln!("FAILED: quotation.create commit: {error:?}");
            Error::Invalid
        })?;
    let quote_id = assert_created_identity(
        db,
        registry,
        manager,
        "quotation",
        &quote_commit["results"][0],
    )
    .await?;

    // 3. Invalid transitions name current status, allowed next statuses, and expiry.
    let draft_accept = plans
        .preview(
            db,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.quotation.transition".into(),
                input: json!({
                    "company_id": COMPANY,
                    "id": quote_id,
                    "revision": 1,
                    "status": "accepted"
                }),
            }],
        )
        .await
        .map_err(|error| {
            eprintln!("FAILED: preview draft -> accepted: {error:?}");
            Error::Invalid
        })?;
    let msg = status_error(&draft_accept);
    check(
        draft_accept["valid"] == false
            && msg.contains("draft")
            && msg.contains("accepted")
            && msg.contains("Allowed next statuses from draft: sent."),
        &format!("draft -> accepted quotation error names current and allowed statuses ({msg})"),
    )?;

    // Move draft -> sent, then test premature sent -> expired.
    plans
        .commit(
            db,
            manager,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.quotation.transition".into(),
                input: json!({
                    "company_id": COMPANY,
                    "id": quote_id,
                    "revision": 1,
                    "status": "sent"
                }),
            }],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let premature_expire = plans
        .preview(
            db,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.quotation.transition".into(),
                input: json!({
                    "company_id": COMPANY,
                    "id": quote_id,
                    "revision": 2,
                    "status": "expired"
                }),
            }],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let msg = status_error(&premature_expire);
    check(
        premature_expire["valid"] == false
            && msg.contains("valid_until")
            && msg.contains("accepted, rejected"),
        &format!("premature sent -> expired names valid_until and allowed statuses ({msg})"),
    )?;

    // Insert a sent quotation whose valid_until has passed and check expiry error.
    let expired_quote_id: i64 = checking
        .query_one(
            "INSERT INTO commerce_sales_documents(tenant_id,company_id,kind,number,status,facts) \
             VALUES($1,$2,'quotation',9101,'sent',$3::jsonb) RETURNING id",
            &[
                &TENANT,
                &COMPANY,
                &json!({
                    "customer_kind": "company",
                    "customer_id": 2,
                    "customer_code": "company_002",
                    "currency_code": "MYR",
                    "price_on": "2000-01-01",
                    "valid_until": "2000-01-01",
                    "reference": "EXPIRED-PROOF",
                    "lines": [{"line_number": 1, "description": "Old Quote", "quantity": "1", "unit": "pcs", "unit_price": "10.00", "tax_code": "ZERO", "tax_rate": "0", "subtotal": "10.00", "tax_total": "0.00", "total": "10.00"}],
                    "subtotal": "10.00",
                    "tax_total": "0.00",
                    "total": "10.00"
                }),
            ],
        )
        .await?
        .get(0);
    let accept_expired = plans
        .preview(
            db,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.quotation.transition".into(),
                input: json!({
                    "company_id": COMPANY,
                    "id": expired_quote_id,
                    "revision": 1,
                    "status": "accepted"
                }),
            }],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let msg = status_error(&accept_expired);
    check(
        accept_expired["valid"] == false
            && msg.contains("2000-01-01")
            && msg.contains("valid_until")
            && msg.contains("expired"),
        &format!("expired sent -> accepted names valid_until and expired ({msg})"),
    )?;

    // Accept the active quotation, create an order from it, and verify `created` on order.create.
    plans
        .commit(
            db,
            manager,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.quotation.transition".into(),
                input: json!({
                    "company_id": COMPANY,
                    "id": quote_id,
                    "revision": 2,
                    "status": "accepted"
                }),
            }],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let order_commit = plans
        .commit(
            db,
            manager,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.order.create".into(),
                input: json!({
                    "company_id": COMPANY,
                    "quotation_id": quote_id
                }),
            }],
        )
        .await
        .map_err(|error| {
            eprintln!("FAILED: order.create commit: {error:?}");
            Error::Invalid
        })?;
    let order_id =
        assert_created_identity(db, registry, manager, "order", &order_commit["results"][0])
            .await?;

    // Confirm the order, create a draft delivery, verify `created` and draft -> delivered refusal.
    plans
        .commit(
            db,
            manager,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.order.transition".into(),
                input: json!({
                    "company_id": COMPANY,
                    "id": order_id,
                    "revision": 1,
                    "status": "confirmed"
                }),
            }],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let delivery_commit = plans
        .commit(
            db,
            manager,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.delivery.create".into(),
                input: json!({
                    "company_id": COMPANY,
                    "order_id": order_id
                }),
            }],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let delivery_id = assert_created_identity(
        db,
        registry,
        manager,
        "delivery",
        &delivery_commit["results"][0],
    )
    .await?;
    let skip_shipped = plans
        .preview(
            db,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.delivery.transition".into(),
                input: json!({
                    "company_id": COMPANY,
                    "id": delivery_id,
                    "revision": 1,
                    "status": "delivered"
                }),
            }],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let msg = status_error(&skip_shipped);
    check(
        skip_shipped["valid"] == false
            && msg.contains("draft")
            && msg.contains("shipped, cancelled"),
        &format!("draft -> delivered delivery error names allowed statuses ({msg})"),
    )?;

    // Ship and deliver the delivery, then verify return.create returns both id and number.
    for (rev, status) in [(1_i64, "shipped"), (2_i64, "delivered")] {
        plans
            .commit(
                db,
                manager,
                &Held(manager),
                &[PlannedOperation {
                    key: "commerce.sales.delivery.transition".into(),
                    input: json!({
                        "company_id": COMPANY,
                        "id": delivery_id,
                        "revision": rev,
                        "status": status
                    }),
                }],
            )
            .await
            .map_err(|_| Error::Invalid)?;
    }
    let return_commit = plans
        .commit(
            db,
            manager,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.return.create".into(),
                input: json!({
                    "company_id": COMPANY,
                    "order_id": order_id,
                    "reason": "Damaged in transit"
                }),
            }],
        )
        .await
        .map_err(|error| {
            eprintln!("FAILED: return.create commit: {error:?}");
            Error::Invalid
        })?;
    let _return_id = assert_created_identity(
        db,
        registry,
        manager,
        "return",
        &return_commit["results"][0],
    )
    .await?;

    Ok(())
}
