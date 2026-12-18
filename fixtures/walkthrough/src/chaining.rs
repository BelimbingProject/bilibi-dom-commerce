//! Single-plan `$ref` chaining (quote -> order -> delivery), `number` lookup on
//! `.get` / `.transition`, and `current_revision` on stale-revision conflicts.
use crate::{check, Held, COMPANY, TENANT};
use bilibi_agent_api::{
    plans::{PlannedOperation, Plans},
    Registry,
};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

async fn doc_count(checking: &bilibi_walkthrough_fixture::Checking) -> Result<i64> {
    Ok(checking
        .query_one(
            "SELECT count(*) FROM commerce_sales_documents WHERE tenant_id=$1",
            &[&TENANT],
        )
        .await?
        .get(0))
}

fn op(key: &str, input: Value) -> PlannedOperation {
    PlannedOperation {
        key: key.into(),
        input,
    }
}

pub(crate) async fn run(
    db: &mut Db,
    registry: &Registry,
    plans: &Plans,
    checking: &bilibi_walkthrough_fixture::Checking,
    manager: &Scope,
    outsider: &Scope,
) -> Result<()> {
    // 0. Guide documents $ref chaining, revision progression, and number lookup.
    {
        let client = db.get().await?;
        let guide = registry
            .guide(&**client, manager, "commerce.sales.quotation")
            .await
            .map_err(|_| Error::Invalid)?;
        let body = guide["body"].as_str().unwrap_or("");
        check(
            body.contains("$ref")
                && body.contains("1.id")
                && body.contains("current_revision")
                && body.contains("#2"),
            "quotation guide documents $ref chaining, revision progression, current_revision, and number lookup",
        )?;
    }
    db.release();

    // 1. Single-plan preview & atomic commit of the full chain in ONE plan:
    //    quotation.create -> sent -> accepted -> order.create -> confirmed
    //    -> delivery.create -> shipped -> delivered.
    let before_count = doc_count(checking).await?;
    let full_chain = vec![
        op(
            "commerce.sales.quotation.create",
            json!({
                "company_id": COMPANY,
                "customer_kind": "company",
                "customer_code": "company_002",
                "currency_code": "MYR",
                "valid_until": "2999-12-31",
                "reference": "CHAIN-FULL-01",
                "lines": [{
                    "description": "Chained Widget",
                    "quantity": "5",
                    "unit": "pcs",
                    "unit_price": "20.00",
                    "tax_code": "ZERO",
                    "tax_rate": "0"
                }]
            }),
        ),
        op(
            "commerce.sales.quotation.transition",
            json!({
                "company_id": COMPANY,
                "id": {"$ref": "1.id"},
                "revision": 1,
                "status": "sent"
            }),
        ),
        op(
            "commerce.sales.quotation.transition",
            json!({
                "company_id": COMPANY,
                "id": {"$ref": "1.id"},
                "revision": 2,
                "status": "accepted"
            }),
        ),
        op(
            "commerce.sales.order.create",
            json!({
                "company_id": COMPANY,
                "quotation_id": {"$ref": "1.id"}
            }),
        ),
        op(
            "commerce.sales.order.transition",
            json!({
                "company_id": COMPANY,
                "id": {"$ref": "4.id"},
                "revision": 1,
                "status": "confirmed"
            }),
        ),
        op(
            "commerce.sales.delivery.create",
            json!({
                "company_id": COMPANY,
                "order_id": {"$ref": "4.id"},
                "reference": "CHAIN-DEL-01"
            }),
        ),
        op(
            "commerce.sales.delivery.transition",
            json!({
                "company_id": COMPANY,
                "id": {"$ref": "6.id"},
                "revision": 1,
                "status": "shipped"
            }),
        ),
        op(
            "commerce.sales.delivery.transition",
            json!({
                "company_id": COMPANY,
                "id": {"$ref": "6.id"},
                "revision": 2,
                "status": "delivered"
            }),
        ),
    ];

    let chain_preview = plans
        .preview(db, &Held(manager), &full_chain)
        .await
        .map_err(|error| {
            eprintln!("FAILED: full chain preview: {error:?}");
            Error::Invalid
        })?;
    let after_preview_count = doc_count(checking).await?;
    check(
        chain_preview["valid"] == true && after_preview_count == before_count,
        "full 8-step quote->order->delivery chain previews valid and persists zero rows",
    )?;

    let chain_commit = plans
        .commit(db, manager, &Held(manager), &full_chain)
        .await
        .map_err(|error| {
            eprintln!("FAILED: full chain commit: {error:?}");
            Error::Invalid
        })?;
    let q_id = chain_commit["results"][0]["result"]["result"]["id"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    let q_num = chain_commit["results"][0]["result"]["result"]["number"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    let o_id = chain_commit["results"][3]["result"]["result"]["id"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    let o_num = chain_commit["results"][3]["result"]["result"]["number"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    let d_id = chain_commit["results"][5]["result"]["result"]["id"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    let d_num = chain_commit["results"][5]["result"]["result"]["number"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();

    let after_commit_count = doc_count(checking).await?;
    check(
        after_commit_count == before_count + 3
            && chain_commit["results"][2]["result"]["result"]["record"]["status"] == "accepted"
            && chain_commit["results"][2]["result"]["result"]["record"]["revision"] == 3
            && chain_commit["results"][4]["result"]["result"]["record"]["status"] == "confirmed"
            && chain_commit["results"][4]["result"]["result"]["record"]["revision"] == 2
            && chain_commit["results"][4]["result"]["result"]["record"]["facts"]["quotation_id"]
                == q_id
            && chain_commit["results"][7]["result"]["result"]["record"]["status"] == "delivered"
            && chain_commit["results"][7]["result"]["result"]["record"]["revision"] == 3
            && chain_commit["results"][7]["result"]["result"]["record"]["facts"]["order_id"]
                == o_id,
        "full 8-step quote->order->delivery chain commits atomically with linked IDs and final statuses",
    )?;

    // 2. Chained quotation.create -> quotation.patch_lines($ref) -> quotation.transition($ref)
    //    plus quotation.duplicate($ref) in ONE plan.
    let before_patch_chain = doc_count(checking).await?;
    let patch_chain = vec![
        op(
            "commerce.sales.quotation.create",
            json!({
                "company_id": COMPANY,
                "customer_kind": "company",
                "customer_code": "company_002",
                "currency_code": "MYR",
                "valid_until": "2999-12-31",
                "reference": "CHAIN-PATCH-01",
                "lines": [{
                    "description": "Base Item",
                    "quantity": "2",
                    "unit": "pcs",
                    "unit_price": "10.00",
                    "tax_code": "ZERO",
                    "tax_rate": "0"
                }]
            }),
        ),
        op(
            "commerce.sales.quotation.patch_lines",
            json!({
                "company_id": COMPANY,
                "id": {"$ref": "1.id"},
                "revision": 1,
                "changes": [
                    {"action": "update", "line_number": 1, "quantity": "3"},
                    {
                        "action": "add",
                        "description": "Added Item",
                        "quantity": "1",
                        "unit": "box",
                        "unit_price": "25.00",
                        "tax_code": "ZERO",
                        "tax_rate": "0"
                    }
                ]
            }),
        ),
        op(
            "commerce.sales.quotation.transition",
            json!({
                "company_id": COMPANY,
                "id": {"$ref": "1.id"},
                "revision": 2,
                "status": "sent"
            }),
        ),
        op(
            "commerce.sales.quotation.duplicate",
            json!({
                "company_id": COMPANY,
                "id": {"$ref": "1.id"},
                "reference": "CHAIN-DUP-01"
            }),
        ),
    ];
    let patch_preview = plans
        .preview(db, &Held(manager), &patch_chain)
        .await
        .map_err(|error| {
            eprintln!("FAILED: patch_lines chain preview: {error:?}");
            Error::Invalid
        })?;
    check(
        patch_preview["valid"] == true && doc_count(checking).await? == before_patch_chain,
        "quotation.create -> patch_lines($ref) -> transition($ref) -> duplicate($ref) previews valid with zero persisted rows",
    )?;
    let patch_commit = plans
        .commit(db, manager, &Held(manager), &patch_chain)
        .await
        .map_err(|error| {
            eprintln!("FAILED: patch_lines chain commit: {error:?}");
            Error::Invalid
        })?;
    let dup_q_id = patch_commit["results"][3]["result"]["result"]["id"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    let dup_q_num = patch_commit["results"][3]["result"]["result"]["number"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    check(
        doc_count(checking).await? == before_patch_chain + 2
            && patch_commit["results"][2]["result"]["result"]["record"]["status"] == "sent"
            && patch_commit["results"][2]["result"]["result"]["record"]["revision"] == 3
            && patch_commit["results"][2]["result"]["result"]["record"]["facts"]["total"]
                == "55.00"
            && patch_commit["results"][3]["result"]["result"]["record"]["status"] == "draft"
            && patch_commit["results"][3]["result"]["result"]["record"]["facts"]["total"]
                == "55.00",
        "quotation.create -> patch_lines($ref) -> transition($ref) -> duplicate($ref) commits atomically with updated totals",
    )?;

    // 3. Invalid mid-chain steps refuse cleanly in preview AND roll back atomically on commit.
    let before_invalid = doc_count(checking).await?;

    // 3a. Wrong revision on chained transition step 2.
    let bad_rev_plan = vec![
        op(
            "commerce.sales.quotation.create",
            json!({
                "company_id": COMPANY,
                "customer_kind": "company",
                "customer_code": "company_002",
                "currency_code": "MYR",
                "valid_until": "2999-12-31",
                "reference": "CHAIN-BAD-REV",
                "lines": [{
                    "description": "Item",
                    "quantity": "1",
                    "unit": "pcs",
                    "unit_price": "10.00",
                    "tax_code": "ZERO",
                    "tax_rate": "0"
                }]
            }),
        ),
        op(
            "commerce.sales.quotation.transition",
            json!({
                "company_id": COMPANY,
                "id": {"$ref": "1.id"},
                "revision": 99,
                "status": "sent"
            }),
        ),
    ];
    let bad_rev_preview = plans
        .preview(db, &Held(manager), &bad_rev_plan)
        .await
        .map_err(|_| Error::Invalid)?;
    let bad_rev_commit = plans
        .commit(db, manager, &Held(manager), &bad_rev_plan)
        .await;
    check(
        bad_rev_preview["valid"] == false
            && bad_rev_preview["results"][1]["error"]
                == json!({"code": "rejected", "reason": "record_changed", "current_revision": 1})
            && bad_rev_commit.is_err()
            && doc_count(checking).await? == before_invalid,
        "wrong revision on chained step 2 refuses in preview with current_revision=1 and rolls back commit",
    )?;

    // 3b. Invalid status transition on chained step 2 (draft -> expired).
    let bad_status_plan = vec![
        bad_rev_plan[0].clone(),
        op(
            "commerce.sales.quotation.transition",
            json!({
                "company_id": COMPANY,
                "id": {"$ref": "1.id"},
                "revision": 1,
                "status": "expired"
            }),
        ),
    ];
    let bad_status_preview = plans
        .preview(db, &Held(manager), &bad_status_plan)
        .await
        .map_err(|_| Error::Invalid)?;
    let bad_status_msg = bad_status_preview["results"][1]["error"]["fields"]["status"][0]
        .as_str()
        .unwrap_or("");
    let bad_status_commit = plans
        .commit(db, manager, &Held(manager), &bad_status_plan)
        .await;
    check(
        bad_status_preview["valid"] == false
            && bad_status_msg
                .contains("Allowed next statuses from draft: sent, accepted, rejected.")
            && bad_status_commit.is_err()
            && doc_count(checking).await? == before_invalid,
        "invalid draft->expired on chained step 2 refuses in preview and rolls back commit",
    )?;

    // 3c. Order from unaccepted quotation in same plan refuses in preview and commit.
    let unaccepted_order_plan = vec![
        bad_rev_plan[0].clone(),
        op(
            "commerce.sales.quotation.transition",
            json!({
                "company_id": COMPANY,
                "id": {"$ref": "1.id"},
                "revision": 1,
                "status": "sent"
            }),
        ),
        op(
            "commerce.sales.order.create",
            json!({
                "company_id": COMPANY,
                "quotation_id": {"$ref": "1.id"}
            }),
        ),
    ];
    let unaccepted_preview = plans
        .preview(db, &Held(manager), &unaccepted_order_plan)
        .await
        .map_err(|_| Error::Invalid)?;
    let unaccepted_commit = plans
        .commit(db, manager, &Held(manager), &unaccepted_order_plan)
        .await;
    check(
        unaccepted_preview["valid"] == false
            && unaccepted_preview["results"][2]["error"]["fields"]["quotation_id"][0]
                == "Choose an accepted quotation."
            && unaccepted_commit.is_err()
            && doc_count(checking).await? == before_invalid,
        "order.create referencing non-accepted quotation $ref refuses in preview and rolls back commit",
    )?;

    // 3d. Zero-line quotation sent in same plan rolls back atomically on commit.
    let empty_send_plan = vec![
        op(
            "commerce.sales.quotation.create",
            json!({
                "company_id": COMPANY,
                "customer_kind": "company",
                "customer_code": "company_002",
                "currency_code": "MYR",
                "valid_until": "2999-12-31",
                "reference": "CHAIN-EMPTY-SEND",
                "lines": []
            }),
        ),
        op(
            "commerce.sales.quotation.transition",
            json!({
                "company_id": COMPANY,
                "id": {"$ref": "1.id"},
                "revision": 1,
                "status": "sent"
            }),
        ),
    ];
    let empty_send_commit = plans
        .commit(db, manager, &Held(manager), &empty_send_plan)
        .await;
    check(
        empty_send_commit.is_err() && doc_count(checking).await? == before_invalid,
        "zero-line quotation.create -> transition(sent) rolls back atomically on commit without persisting step 1",
    )?;

    // 3e. Multi-step existing-record stale revision (no $ref) caught by simulated preview.
    let existing_stale_plan = vec![
        op(
            "commerce.sales.quotation.transition",
            json!({
                "company_id": COMPANY,
                "id": dup_q_id,
                "revision": 1,
                "status": "sent"
            }),
        ),
        op(
            "commerce.sales.quotation.transition",
            json!({
                "company_id": COMPANY,
                "id": dup_q_id,
                "revision": 1,
                "status": "accepted"
            }),
        ),
    ];
    let existing_stale_preview = plans
        .preview(db, &Held(manager), &existing_stale_plan)
        .await
        .map_err(|_| Error::Invalid)?;
    check(
        existing_stale_preview["valid"] == false
            && existing_stale_preview["results"][0]["valid"] == true
            && existing_stale_preview["results"][1]["error"]
                == json!({"code": "rejected", "reason": "record_changed", "current_revision": 2}),
        "multi-step existing-record plan carries state in preview and catches stale step 2 with current_revision=2",
    )?;

    // 4. Stale revision on Commerce update / transition / patch_lines reports current_revision (#1517).
    for (label, step, expected_rev) in [
        (
            "quotation.transition",
            op(
                "commerce.sales.quotation.transition",
                json!({"company_id": COMPANY, "id": q_id, "revision": 1, "status": "sent"}),
            ),
            3_i64,
        ),
        (
            "quotation.update",
            op(
                "commerce.sales.quotation.update",
                json!({"company_id": COMPANY, "id": dup_q_id, "revision": 9, "reference": "STALE"}),
            ),
            1_i64,
        ),
        (
            "quotation.patch_lines",
            op(
                "commerce.sales.quotation.patch_lines",
                json!({
                    "company_id": COMPANY,
                    "id": dup_q_id,
                    "revision": 9,
                    "changes": [{"action": "update", "line_number": 1, "quantity": "4"}]
                }),
            ),
            1_i64,
        ),
        (
            "order.transition",
            op(
                "commerce.sales.order.transition",
                json!({"company_id": COMPANY, "id": o_id, "revision": 1, "status": "cancelled", "reason": "stale"}),
            ),
            2_i64,
        ),
        (
            "delivery.transition",
            op(
                "commerce.sales.delivery.transition",
                json!({"company_id": COMPANY, "id": d_id, "revision": 1, "status": "delivered"}),
            ),
            3_i64,
        ),
    ] {
        let preview = plans
            .preview(db, &Held(manager), &[step])
            .await
            .map_err(|_| Error::Invalid)?;
        check(
            preview["valid"] == false
                && preview["results"][0]["error"]
                    == json!({"code": "rejected", "reason": "record_changed", "current_revision": expected_rev}),
            &format!("stale revision on {label} returns record_changed with current_revision={expected_rev}"),
        )?;
    }

    // 5. User-facing `number` lookup on `.get` and `.transition` (both "N" and "#N").
    for (kind, id, num) in [
        ("quotation", q_id, q_num.as_str()),
        ("order", o_id, o_num.as_str()),
        ("delivery", d_id, d_num.as_str()),
    ] {
        let by_plain = registry
            .read(
                db,
                manager,
                &format!("commerce.sales.{kind}.get"),
                &json!({"company_id": COMPANY, "number": num}),
            )
            .await
            .map_err(|_| Error::Invalid)?;
        let by_hash = registry
            .read(
                db,
                manager,
                &format!("commerce.sales.{kind}.get"),
                &json!({"company_id": COMPANY, "number": format!("#{num}")}),
            )
            .await
            .map_err(|_| Error::Invalid)?;
        check(
            by_plain["result"]["id"] == id
                && by_hash["result"]["id"] == id
                && by_plain["result"]["number"] == num
                && by_hash["result"]["number"] == num,
            &format!("{kind}.get resolves by number \"{num}\" and \"#{num}\" to id {id}"),
        )?;
    }

    // Transition dup_q (currently draft rev 1) via number "#<dup_q_num>" -> sent -> accepted,
    // create an order, confirm order by plain number, create delivery, ship delivery by "#number".
    let num_transition_plan = vec![
        op(
            "commerce.sales.quotation.transition",
            json!({
                "company_id": COMPANY,
                "number": format!("#{dup_q_num}"),
                "revision": 1,
                "status": "sent"
            }),
        ),
        op(
            "commerce.sales.quotation.transition",
            json!({
                "company_id": COMPANY,
                "number": dup_q_num,
                "revision": 2,
                "status": "accepted"
            }),
        ),
        op(
            "commerce.sales.order.create",
            json!({
                "company_id": COMPANY,
                "quotation_id": dup_q_id
            }),
        ),
    ];
    let num_preview = plans
        .preview(db, &Held(manager), &num_transition_plan)
        .await
        .map_err(|error| {
            eprintln!("FAILED: number transition plan preview: {error:?}");
            Error::Invalid
        })?;
    check(
        num_preview["valid"] == true,
        "chained quotation.transition by number (#N and N) -> order.create previews valid",
    )?;
    let num_commit = plans
        .commit(db, manager, &Held(manager), &num_transition_plan)
        .await
        .map_err(|error| {
            eprintln!("FAILED: number transition plan commit: {error:?}");
            Error::Invalid
        })?;
    let num_order_num = num_commit["results"][2]["result"]["result"]["number"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    let num_order_id = num_commit["results"][2]["result"]["result"]["id"]
        .as_i64()
        .ok_or(Error::Invalid)?;

    let confirm_by_num = plans
        .commit(
            db,
            manager,
            &Held(manager),
            &[
                op(
                    "commerce.sales.order.transition",
                    json!({
                        "company_id": COMPANY,
                        "number": num_order_num,
                        "revision": 1,
                        "status": "confirmed"
                    }),
                ),
                op(
                    "commerce.sales.delivery.create",
                    json!({
                        "company_id": COMPANY,
                        "order_id": num_order_id
                    }),
                ),
            ],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let num_del_num = confirm_by_num["results"][1]["result"]["result"]["number"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    let ship_by_num = plans
        .commit(
            db,
            manager,
            &Held(manager),
            &[op(
                "commerce.sales.delivery.transition",
                json!({
                    "company_id": COMPANY,
                    "number": format!("#{num_del_num}"),
                    "revision": 1,
                    "status": "shipped"
                }),
            )],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    check(
        ship_by_num["results"][0]["result"]["result"]["record"]["status"] == "shipped",
        "order.transition and delivery.transition succeed targeting documents by user-facing number",
    )?;

    // Ambiguous (both id and number), missing (neither), and malformed number are refused cleanly.
    let dual_get = registry
        .read(
            db,
            manager,
            "commerce.sales.quotation.get",
            &json!({"company_id": COMPANY, "id": q_id, "number": q_num}),
        )
        .await;
    let neither_get = registry
        .read(
            db,
            manager,
            "commerce.sales.quotation.get",
            &json!({"company_id": COMPANY}),
        )
        .await;
    let bad_num_get = registry
        .read(
            db,
            manager,
            "commerce.sales.quotation.get",
            &json!({"company_id": COMPANY, "number": "##2"}),
        )
        .await;
    check(
        dual_get.is_err() && neither_get.is_err() && bad_num_get.is_err(),
        "get refuses dual id+number, missing id/number, and malformed number",
    )?;

    let dual_ref_preview = plans
        .preview(
            db,
            &Held(manager),
            &[
                bad_rev_plan[0].clone(),
                op(
                    "commerce.sales.quotation.transition",
                    json!({
                        "company_id": COMPANY,
                        "id": {"$ref": "1.id"},
                        "number": q_num,
                        "revision": 1,
                        "status": "sent"
                    }),
                ),
            ],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    check(
        dual_ref_preview["valid"] == false
            && dual_ref_preview["results"][1]["error"]["fields"]["id"][0]
                == "Choose a document by its id or its number, not both.",
        "transition refuses combining $ref id and number",
    )?;

    // 6. Unauthorized caller and cross-company $ref / number lookups fail closed.
    let unauth_chain_preview = plans
        .preview(db, &Held(outsider), &full_chain)
        .await
        .map_err(|_| Error::Invalid)?;
    let unauth_num_get = registry
        .read(
            db,
            outsider,
            "commerce.sales.quotation.get",
            &json!({"company_id": COMPANY, "number": q_num}),
        )
        .await;
    let unauth_stale = plans
        .preview(
            db,
            &Held(outsider),
            &[op(
                "commerce.sales.quotation.transition",
                json!({"company_id": COMPANY, "id": q_id, "revision": 1, "status": "sent"}),
            )],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    check(
        unauth_chain_preview["valid"] == false
            && unauth_chain_preview["results"][0]["error"]["code"] == "missing_capability"
            && unauth_num_get.is_err()
            && unauth_stale["valid"] == false
            && unauth_stale["results"][0]["error"]["code"] == "missing_capability"
            && unauth_stale["results"][0]["error"]["current_revision"].is_null(),
        "unauthorized caller is refused on $ref chain, number lookup, and stale transition without leaking current_revision",
    )?;

    // Cross-company $ref (step 1 creates in company 1; step 2 targets company 2 which is a customer company).
    let cross_company_chain = vec![
        bad_rev_plan[0].clone(),
        op(
            "commerce.sales.quotation.transition",
            json!({
                "company_id": 2,
                "id": {"$ref": "1.id"},
                "revision": 1,
                "status": "sent"
            }),
        ),
    ];
    let cross_company_preview = plans
        .preview(db, &Held(manager), &cross_company_chain)
        .await
        .map_err(|_| Error::Invalid)?;
    let cross_company_commit = plans
        .commit(db, manager, &Held(manager), &cross_company_chain)
        .await;
    let cross_company_num_get = registry
        .read(
            db,
            manager,
            "commerce.sales.quotation.get",
            &json!({"company_id": 2, "number": q_num}),
        )
        .await;
    check(
        cross_company_preview["valid"] == false
            && cross_company_commit.is_err()
            && cross_company_num_get.is_err(),
        "cross-company $ref chain and cross-company number lookup fail closed",
    )?;

    Ok(())
}
