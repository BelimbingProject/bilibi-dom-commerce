//! End-to-end proof for single-line edits (`commerce.sales.quotation.patch_lines`
//! and `commerce.sales.order.patch_lines`), `Sales::patch_quotation_lines` /
//! `Sales::patch_order_lines`, and the full-replacement `lines` warning on
//! `quotation.update` / `order.update`.
use crate::{check, write, Held, COMPANY};
use bilibi_agent_api::{
    plans::{PlannedOperation, Plans},
    Registry,
};
use bilibi_commerce_sales::Sales;
use bilibi_database::{Db, Error, MutationBoundary, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

async fn preview_error(
    db: &mut Db,
    plans: &Plans,
    scope: &Scope,
    key: &str,
    input: Value,
) -> Result<(bool, Value)> {
    match plans
        .preview(
            db,
            &Held(scope),
            &[PlannedOperation {
                key: key.into(),
                input,
            }],
        )
        .await
    {
        Ok(val) => Ok((val["valid"] == false, val["results"][0]["error"].clone())),
        Err(err) => Ok((true, json!({"error": err.to_string()}))),
    }
}

pub(crate) async fn run(
    db: &mut Db,
    registry: &Registry,
    plans: &Plans,
    sales: &Sales,
    boundary: &MutationBoundary,
    checking: &bilibi_walkthrough_fixture::Checking,
    manager: &Scope,
    outsider: &Scope,
) -> Result<()> {
    // 1. Verify `describe` warnings on quotation.update and order.update,
    //    `describe` metadata on patch_lines, and QUOTATION_GUIDE updates.
    {
        let client = db.get().await?;
        for (update_key, patch_key) in [
            (
                "commerce.sales.quotation.update",
                "commerce.sales.quotation.patch_lines",
            ),
            (
                "commerce.sales.order.update",
                "commerce.sales.order.patch_lines",
            ),
        ] {
            let desc = registry
                .describe(&**client, manager, update_key)
                .await
                .map_err(|error| {
                    eprintln!("FAILED: describe {update_key}: {error:?}");
                    Error::Invalid
                })?;
            let summary = desc["summary"].as_str().unwrap_or("");
            let lines_desc = desc["input"]["properties"]["lines"]["description"]
                .as_str()
                .unwrap_or("");
            check(
                summary.contains("replaces the entire line list")
                    && summary.contains(patch_key)
                    && lines_desc.contains("replaces the entire line list")
                    && lines_desc.contains(patch_key),
                &format!(
                    "describe {update_key} warns in summary and lines description that lines replaces the entire list and points to {patch_key}"
                ),
            )?;

            let patch_desc = registry
                .describe(&**client, manager, patch_key)
                .await
                .map_err(|error| {
                    eprintln!("FAILED: describe {patch_key}: {error:?}");
                    Error::Invalid
                })?;
            check(
                patch_desc["creates"].is_null()
                    && patch_desc["output"]["properties"]["id"]["type"] == "integer"
                    && patch_desc["output"]["properties"]["number"]["type"] == "string"
                    && patch_desc["input"]["properties"]["changes"]["type"] == "array",
                &format!(
                    "describe {patch_key} exposes valid schema, creates: null, and id + number output"
                ),
            )?;
        }

        let guide = registry
            .guide(&**client, manager, "commerce.sales.quotation")
            .await
            .map_err(|_| Error::Invalid)?;
        let body = guide["body"].as_str().unwrap_or("");
        check(
            body.contains("commerce.sales.quotation.patch_lines")
                && body.contains("commerce.sales.order.patch_lines")
                && body.contains("replaces the entire line list"),
            "quotation guide documents patch_lines operations and full-replacement warning",
        )?;
    }
    db.release();

    // 2. Seed two active products with explicit customer price tiers so we prove
    //    both preserving product_id and auto-resolving unit_price on add/switch.
    let prod_a = write(
        db,
        plans,
        manager,
        "core.product.create",
        json!({
            "code": "PATCH-P1",
            "name": "Patch Sensor A",
            "kind": "goods",
            "base_unit": "pcs"
        }),
    )
    .await?;
    let prod_a_id = prod_a["id"].as_i64().ok_or(Error::Invalid)?;

    let prod_b = write(
        db,
        plans,
        manager,
        "core.product.create",
        json!({
            "code": "PATCH-P2",
            "name": "Patch Controller B",
            "kind": "goods",
            "base_unit": "unit"
        }),
    )
    .await?;
    let prod_b_id = prod_b["id"].as_i64().ok_or(Error::Invalid)?;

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
            "product_id": prod_a_id,
            "currency_code": "MYR",
            "unit_price": "25.00"
        }),
    )
    .await?;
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
            "product_id": prod_b_id,
            "currency_code": "MYR",
            "unit_price": "40.00"
        }),
    )
    .await?;

    // 3. Draft quotation: create with 2 lines (product-backed + typed), then
    //    update single field, add lines (append + insert_at), and remove + update atomically.
    let quote = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "reference": "PATCH-Q-1",
            "lines": [
                {
                    "product_id": prod_a_id,
                    "description": "Custom Sensor Label",
                    "quantity": "2",
                    "tax_code": "SST",
                    "tax_rate": "10"
                },
                {
                    "description": "Installation Fee",
                    "unit": "job",
                    "quantity": "1",
                    "unit_price": "100.00",
                    "tax_code": "NONE",
                    "tax_rate": "0"
                }
            ]
        }),
    )
    .await?;
    let q_id = quote["id"].as_i64().ok_or(Error::Invalid)?;
    let q_num = quote["number"].as_str().ok_or(Error::Invalid)?.to_owned();
    let q_rev1 = quote["record"]["revision"].as_i64().ok_or(Error::Invalid)?;
    check(
        quote["record"]["facts"]["subtotal"] == "150.00"
            && quote["record"]["facts"]["tax_total"] == "5.00"
            && quote["record"]["facts"]["total"] == "155.00",
        "initial 2-line draft quotation totals are 150.00 + 5.00 = 155.00",
    )?;

    // 3a. Update ONLY quantity on line 1: preserves product_id, custom description,
    //     unit, unit_price, tax_code, tax_rate, AND leaves line 2 untouched.
    let q_step1 = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": q_id,
            "revision": q_rev1,
            "changes": [
                {"action": "update", "line_number": 1, "quantity": "4"}
            ]
        }),
    )
    .await?;
    let q_rev2 = q_step1["record"]["revision"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    let l1 = &q_step1["record"]["facts"]["lines"][0];
    let l2 = &q_step1["record"]["facts"]["lines"][1];
    check(
        q_step1["id"].as_i64() == Some(q_id)
            && q_step1["number"].as_str() == Some(q_num.as_str())
            && q_rev2 == q_rev1 + 1
            && q_step1["record"]["facts"]["lines"]
                .as_array()
                .is_some_and(|a| a.len() == 2)
            && l1["product_id"].as_i64() == Some(prod_a_id)
            && l1["product_code"] == "PATCH-P1"
            && l1["description"] == "Custom Sensor Label"
            && l1["unit"] == "pcs"
            && l1["unit_price"] == "25.00"
            && l1["quantity"] == "4"
            && l1["tax_code"] == "SST"
            && l1["tax_rate"] == "10"
            && l1["subtotal"] == "100.00"
            && l1["tax_total"] == "10.00"
            && l2["description"] == "Installation Fee"
            && l2["unit_price"] == "100.00"
            && q_step1["record"]["facts"]["subtotal"] == "200.00"
            && q_step1["record"]["facts"]["tax_total"] == "10.00"
            && q_step1["record"]["facts"]["total"] == "210.00",
        "quotation patch_lines update on quantity preserves product_id, custom fields, untouched lines and recalculates totals",
    )?;

    // 3b. Add a product line (auto-resolving unit_price) and insert a typed line at position 2.
    let q_step2 = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": q_id,
            "revision": q_rev2,
            "changes": [
                {
                    "action": "add",
                    "product_id": prod_b_id,
                    "quantity": "2",
                    "tax_code": "SST",
                    "tax_rate": "10"
                },
                {
                    "action": "add",
                    "insert_at": 2,
                    "description": "Expedited Handling",
                    "unit": "lot",
                    "quantity": "1",
                    "unit_price": "20.00",
                    "tax_rate": "0"
                }
            ]
        }),
    )
    .await?;
    let q_rev3 = q_step2["record"]["revision"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    let q_lines2 = q_step2["record"]["facts"]["lines"]
        .as_array()
        .ok_or(Error::Invalid)?;
    check(
        q_rev3 == q_rev2 + 1
            && q_lines2.len() == 4
            && q_lines2[0]["line_number"] == 1
            && q_lines2[0]["product_id"].as_i64() == Some(prod_a_id)
            && q_lines2[1]["line_number"] == 2
            && q_lines2[1]["description"] == "Expedited Handling"
            && q_lines2[2]["line_number"] == 3
            && q_lines2[2]["description"] == "Installation Fee"
            && q_lines2[3]["line_number"] == 4
            && q_lines2[3]["product_id"].as_i64() == Some(prod_b_id)
            && q_lines2[3]["unit_price"] == "40.00"
            && q_step2["record"]["facts"]["subtotal"] == "300.00"
            && q_step2["record"]["facts"]["tax_total"] == "18.00"
            && q_step2["record"]["facts"]["total"] == "318.00",
        "quotation patch_lines adds product line with tier pricing and inserts typed line at insert_at=2",
    )?;

    // 3c. Atomic batch: remove line 2 AND update original line 3's unit_price in one call.
    let q_step3 = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": q_id,
            "revision": q_rev3,
            "changes": [
                {"action": "remove", "line_number": 2},
                {"action": "update", "line_number": 3, "unit_price": "150.00"}
            ]
        }),
    )
    .await?;
    let q_rev4 = q_step3["record"]["revision"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    let q_lines3 = q_step3["record"]["facts"]["lines"]
        .as_array()
        .ok_or(Error::Invalid)?;
    check(
        q_rev4 == q_rev3 + 1
            && q_lines3.len() == 3
            && q_lines3[0]["line_number"] == 1
            && q_lines3[0]["product_id"].as_i64() == Some(prod_a_id)
            && q_lines3[1]["line_number"] == 2
            && q_lines3[1]["description"] == "Installation Fee"
            && q_lines3[1]["unit_price"] == "150.00"
            && q_lines3[2]["line_number"] == 3
            && q_lines3[2]["product_id"].as_i64() == Some(prod_b_id)
            && q_step3["record"]["facts"]["subtotal"] == "330.00"
            && q_step3["record"]["facts"]["tax_total"] == "18.00"
            && q_step3["record"]["facts"]["total"] == "348.00",
        "quotation patch_lines removes line 2 and updates original line 3 atomically with 1..N renumbering",
    )?;

    // 3d. Direct Sales facade `patch_quotation_lines` inside MutationBoundary.
    let q_facade = {
        let client = db.get_mut().await?;
        let mut tx = boundary
            .begin(
                client,
                manager.mutation_context("walkthrough.patch_quotation_lines"),
            )
            .await?;
        let rec = sales
            .patch_quotation_lines(
                &mut tx,
                manager,
                &json!({
                    "company_id": COMPANY,
                    "id": q_id,
                    "revision": q_rev4,
                    "changes": [{"action": "remove", "line_number": 3}]
                }),
            )
            .await
            .map_err(|error| {
                eprintln!("FAILED: Sales::patch_quotation_lines: {error:?}");
                Error::Invalid
            })?;
        tx.commit().await?;
        rec
    };
    db.release();
    let q_rev5 = q_facade.revision;
    check(
        q_rev5 == q_rev4 + 1
            && q_facade.facts["lines"]
                .as_array()
                .is_some_and(|a| a.len() == 2)
            && q_facade.facts["subtotal"] == "250.00"
            && q_facade.facts["tax_total"] == "10.00"
            && q_facade.facts["total"] == "260.00",
        "Sales::patch_quotation_lines facade removes line 3 and recalculates totals atomically",
    )?;

    // 4. Draft sales order: add, update single field preserving product_id, remove line,
    //    and verify shipping metadata is preserved.
    let order = write(
        db,
        plans,
        manager,
        "commerce.sales.order.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "reference": "PATCH-SO-1",
            "shipping": {"port_of_loading": "Port Klang"},
            "lines": [
                {
                    "product_id": prod_a_id,
                    "quantity": "3",
                    "tax_code": "SST",
                    "tax_rate": "10"
                },
                {
                    "description": "Delivery Surcharge",
                    "unit": "trip",
                    "quantity": "1",
                    "unit_price": "50.00",
                    "tax_rate": "0"
                }
            ]
        }),
    )
    .await?;
    let o_id = order["id"].as_i64().ok_or(Error::Invalid)?;
    let o_num = order["number"].as_str().ok_or(Error::Invalid)?.to_owned();
    let o_rev1 = order["record"]["revision"].as_i64().ok_or(Error::Invalid)?;

    // 4a. Update line 1 unit_price, add a new product line, and remove line 2 in one patch.
    let o_step1 = write(
        db,
        plans,
        manager,
        "commerce.sales.order.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": o_id,
            "revision": o_rev1,
            "changes": [
                {"action": "update", "line_number": 1, "unit_price": "30.00"},
                {"action": "remove", "line_number": 2},
                {"action": "add", "product_id": prod_b_id, "quantity": "1", "tax_rate": "0"}
            ]
        }),
    )
    .await?;
    let o_rev2 = o_step1["record"]["revision"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    let o_lines = o_step1["record"]["facts"]["lines"]
        .as_array()
        .ok_or(Error::Invalid)?;
    check(
        o_step1["id"].as_i64() == Some(o_id)
            && o_step1["number"].as_str() == Some(o_num.as_str())
            && o_rev2 == o_rev1 + 1
            && o_lines.len() == 2
            && o_lines[0]["product_id"].as_i64() == Some(prod_a_id)
            && o_lines[0]["quantity"] == "3"
            && o_lines[0]["unit_price"] == "30.00"
            && o_lines[0]["tax_code"] == "SST"
            && o_lines[1]["product_id"].as_i64() == Some(prod_b_id)
            && o_lines[1]["unit_price"] == "40.00"
            && o_step1["record"]["shipping"]["port_of_loading"] == "Port Klang"
            && o_step1["record"]["facts"]["subtotal"] == "130.00"
            && o_step1["record"]["facts"]["tax_total"] == "9.00"
            && o_step1["record"]["facts"]["total"] == "139.00",
        "sales order patch_lines updates price preserving product_id, removes line 2, adds product line, preserves shipping, recalculates totals",
    )?;

    // 4b. Sales::patch_order_lines facade.
    let o_facade = {
        let client = db.get_mut().await?;
        let mut tx = boundary
            .begin(
                client,
                manager.mutation_context("walkthrough.patch_order_lines"),
            )
            .await?;
        let rec = sales
            .patch_order_lines(
                &mut tx,
                manager,
                &json!({
                    "company_id": COMPANY,
                    "id": o_id,
                    "revision": o_rev2,
                    "changes": [{"action": "update", "line_number": 2, "quantity": "2"}]
                }),
            )
            .await
            .map_err(|error| {
                eprintln!("FAILED: Sales::patch_order_lines: {error:?}");
                Error::Invalid
            })?;
        tx.commit().await?;
        rec
    };
    db.release();
    let o_rev3 = o_facade.revision;
    check(
        o_rev3 == o_rev2 + 1
            && o_facade.facts["lines"][1]["quantity"] == "2"
            && o_facade.facts["lines"][1]["product_id"].as_i64() == Some(prod_b_id)
            && o_facade.facts["subtotal"] == "170.00"
            && o_facade.facts["tax_total"] == "9.00"
            && o_facade.facts["total"] == "179.00",
        "Sales::patch_order_lines facade updates line 2 quantity preserving product_id and recalculates totals",
    )?;

    // 5. Refusals: stale revision, out-of-range line_number, duplicate line target,
    //    empty changes, non-draft quotation/order, unauthorized caller, cross-tenant caller.

    // 5a. Stale revision returns conflict.
    let (stale_refused, stale_err) = preview_error(
        db,
        plans,
        manager,
        "commerce.sales.quotation.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": q_id,
            "revision": q_rev1,
            "changes": [{"action": "update", "line_number": 1, "quantity": "9"}]
        }),
    )
    .await?;
    check(
        stale_refused && stale_err["code"] == "rejected" && stale_err["reason"] == "record_changed",
        "stale revision on quotation patch_lines is refused with record_changed conflict",
    )?;

    // 5b. Out-of-range line_number (0 and 99) and duplicate targets on same line_number.
    let (zero_refused, _) = preview_error(
        db,
        plans,
        manager,
        "commerce.sales.quotation.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": q_id,
            "revision": q_rev5,
            "changes": [{"action": "update", "line_number": 0, "quantity": "1"}]
        }),
    )
    .await?;
    check(
        zero_refused,
        "line_number=0 on patch_lines is refused cleanly",
    )?;

    let (oor_refused, oor_err) = preview_error(
        db,
        plans,
        manager,
        "commerce.sales.quotation.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": q_id,
            "revision": q_rev5,
            "changes": [{"action": "remove", "line_number": 99}]
        }),
    )
    .await?;
    check(
        oor_refused
            && oor_err["fields"]["changes"][0]
                .as_str()
                .is_some_and(|m| m.contains("does not exist")),
        "out-of-range line_number=99 is refused with an actionable message",
    )?;

    let (dup_refused, dup_err) = preview_error(
        db,
        plans,
        manager,
        "commerce.sales.order.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": o_id,
            "revision": o_rev3,
            "changes": [
                {"action": "update", "line_number": 1, "quantity": "5"},
                {"action": "remove", "line_number": 1}
            ]
        }),
    )
    .await?;
    check(
        dup_refused
            && dup_err["fields"]["changes"][0]
                .as_str()
                .is_some_and(|m| m.contains("targeted more than once")),
        "conflicting update + remove on the same line_number is refused cleanly",
    )?;

    let (empty_refused, _) = preview_error(
        db,
        plans,
        manager,
        "commerce.sales.order.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": o_id,
            "revision": o_rev3,
            "changes": []
        }),
    )
    .await?;
    check(empty_refused, "empty changes array is refused cleanly")?;

    // 5c. Non-draft quotation (sent) and non-draft sales order (confirmed) are refused.
    let q_sent = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.transition",
        json!({
            "company_id": COMPANY,
            "id": q_id,
            "revision": q_rev5,
            "status": "sent"
        }),
    )
    .await?;
    let q_sent_rev = q_sent["record"]["revision"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    let (sent_refused, sent_err) = preview_error(
        db,
        plans,
        manager,
        "commerce.sales.quotation.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": q_id,
            "revision": q_sent_rev,
            "changes": [{"action": "update", "line_number": 1, "quantity": "10"}]
        }),
    )
    .await?;
    check(
        sent_refused
            && sent_err["fields"]["status"][0]
                .as_str()
                .is_some_and(|m| m.contains("Only draft documents can be edited")),
        "sent quotation refuses patch_lines cleanly",
    )?;

    let o_confirmed = write(
        db,
        plans,
        manager,
        "commerce.sales.order.transition",
        json!({
            "company_id": COMPANY,
            "id": o_id,
            "revision": o_rev3,
            "status": "confirmed"
        }),
    )
    .await?;
    let o_conf_rev = o_confirmed["record"]["revision"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    let (conf_refused, conf_err) = preview_error(
        db,
        plans,
        manager,
        "commerce.sales.order.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": o_id,
            "revision": o_conf_rev,
            "changes": [{"action": "update", "line_number": 1, "quantity": "10"}]
        }),
    )
    .await?;
    check(
        conf_refused
            && conf_err["fields"]["status"][0]
                .as_str()
                .is_some_and(|m| m.contains("Only draft documents can be edited")),
        "confirmed sales order refuses patch_lines cleanly",
    )?;

    // 5d. Unauthorized caller (outsider lacking commerce.sales.manage) is refused.
    let fresh_q = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "lines": [{
                "description": "Auth Check Line",
                "unit": "pcs",
                "quantity": "1",
                "unit_price": "10.00",
                "tax_rate": "0"
            }]
        }),
    )
    .await?;
    let fresh_q_id = fresh_q["id"].as_i64().ok_or(Error::Invalid)?;
    let (unauth_refused, _) = preview_error(
        db,
        plans,
        outsider,
        "commerce.sales.quotation.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": fresh_q_id,
            "revision": 1,
            "changes": [{"action": "update", "line_number": 1, "quantity": "2"}]
        }),
    )
    .await?;
    check(
        unauth_refused,
        "unauthorized caller lacking commerce.sales.manage is refused on patch_lines",
    )?;

    // 5e. Cross-tenant document is refused (NotFound).
    let t2_company_id: i64 = checking
        .query_one(
            "SELECT id FROM companies WHERE tenant_id=2 AND deleted_at IS NULL ORDER BY id LIMIT 1",
            &[],
        )
        .await?
        .get(0);
    let t2_order_id: i64 = checking
        .query_one(
            "INSERT INTO commerce_sales_documents(tenant_id,company_id,kind,number,status,facts) \
             VALUES(2,$1,'order',9401,'draft',$2::jsonb) RETURNING id",
            &[
                &t2_company_id,
                &json!({
                    "customer_kind": "company",
                    "customer_id": t2_company_id,
                    "customer_code": "t2-cust",
                    "currency_code": "MYR",
                    "price_on": "2026-01-01",
                    "reference": "T2-PATCH-SECRET",
                    "lines": [{
                        "line_number": 1,
                        "description": "Secret",
                        "unit": "pcs",
                        "quantity": "1",
                        "unit_price": "10.00",
                        "tax_code": null,
                        "tax_rate": "0",
                        "subtotal": "10.00",
                        "tax_total": "0.00",
                        "total": "10.00"
                    }],
                    "subtotal": "10.00",
                    "tax_total": "0.00",
                    "total": "10.00"
                }),
            ],
        )
        .await?
        .get(0);
    let (cross_company_refused, _) = preview_error(
        db,
        plans,
        manager,
        "commerce.sales.order.patch_lines",
        json!({
            "company_id": COMPANY,
            "id": t2_order_id,
            "revision": 1,
            "changes": [{"action": "update", "line_number": 1, "quantity": "9"}]
        }),
    )
    .await?;
    let (cross_tenant_co_refused, _) = preview_error(
        db,
        plans,
        manager,
        "commerce.sales.order.patch_lines",
        json!({
            "company_id": t2_company_id,
            "id": t2_order_id,
            "revision": 1,
            "changes": [{"action": "update", "line_number": 1, "quantity": "9"}]
        }),
    )
    .await?;
    check(
        cross_company_refused && cross_tenant_co_refused,
        "cross-tenant sales order patch_lines is refused under both own company and foreign company",
    )?;

    Ok(())
}
