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
                described["creates"] == json!({"kind": expected_kind, "id_pointer": "/id"}),
                &format!("describe {key} reports creates kind {expected_kind} with /id pointer"),
            )?;
        }
        for key in [
            "commerce.sales.quotation.update",
            "commerce.sales.quotation.transition",
            "commerce.sales.order.update",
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
                && body.contains("Finance receivables"),
            "quotation guide explains the quote -> order -> delivery -> Finance invoice flow",
        )?;
    }
    db.release();

    // 2. Committing quotation.create and order.create populates `created` with
    //    the record kind and resolves the new ID through `id_pointer`.
    let quote_commit = plans
        .commit(
            db,
            manager,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.quotation.create".into(),
                input: json!({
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
                }),
            }],
        )
        .await
        .map_err(|error| {
            eprintln!("FAILED: quotation.create commit: {error:?}");
            Error::Invalid
        })?;
    let quote_entry = &quote_commit["results"][0];
    let quote_id = quote_entry["result"]["result"]
        .pointer("/id")
        .and_then(Value::as_i64)
        .ok_or(Error::Invalid)?;
    check(
        quote_entry["created"] == json!({"kind": "commerce.sales.quotation", "id_pointer": "/id"})
            && quote_id > 0,
        "committing quotation.create populates created and resolves id via /id",
    )?;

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
    let order_entry = &order_commit["results"][0];
    let order_id = order_entry["result"]["result"]
        .pointer("/id")
        .and_then(Value::as_i64)
        .ok_or(Error::Invalid)?;
    check(
        order_entry["created"] == json!({"kind": "commerce.sales.order", "id_pointer": "/id"})
            && order_id > 0,
        "committing order.create populates created and resolves id via /id",
    )?;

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
    let delivery_entry = &delivery_commit["results"][0];
    let delivery_id = delivery_entry["result"]["result"]
        .pointer("/id")
        .and_then(Value::as_i64)
        .ok_or(Error::Invalid)?;
    check(
        delivery_entry["created"]
            == json!({"kind": "commerce.sales.delivery", "id_pointer": "/id"})
            && delivery_id > 0,
        "committing delivery.create populates created and resolves id via /id",
    )?;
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

    Ok(())
}
