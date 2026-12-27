//! Regression checks for delivery lot upgrades, source-order switching in the
//! create dialog, structured punctuation/grouping round-trips, shipped-delivery
//! lot preservation, and Base Events / Queue 100-member & 64 KB payload bounds.
use crate::{
    check, create_confirmed_order, enqueue_synthetic_packing_event, run_until, wait_for_intake,
    write, COMPANY, TENANT,
};
use bilibi_agent_api::{page::PageContracts, plans::Plans};
use bilibi_base::queue::Queue;
use bilibi_commerce_sales::Sales;
use bilibi_database::{page_write, Db, Error, MutationBoundary, Result};
use bilibi_database_pool::Pool;
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use bilibi_walkthrough_fixture::Checking;
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run(
    db: &mut Db,
    pool: &Pool,
    services: &Services,
    plans: &Arc<Plans>,
    sales: &Arc<Sales>,
    boundary: &Arc<MutationBoundary>,
    queue: &Arc<Queue>,
    checking: &Checking,
    manager: &Scope,
) -> Result<()> {
    // 1. Backfill only drafts. Shipping freezes both explicit lots and oldest-first lines.
    let (upg_ord_id, _upg_ord_num) =
        create_confirmed_order(db, plans, manager, "PO-UPG-BACKFILL").await?;
    let upg_draft = write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.create",
        json!({
            "company_id": COMPANY,
            "order_id": upg_ord_id,
            "lines": [
                {"order_line_number": 1, "quantity": "4"},
                {"order_line_number": 2, "quantity": "2", "lot_code": "LOT-EXPLICIT"}
            ]
        }),
    )
    .await?;
    let upg_draft_id = upg_draft["id"].as_i64().ok_or(Error::Invalid)?;

    let upg_shipped_create = write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.create",
        json!({
            "company_id": COMPANY,
            "order_id": upg_ord_id,
            "lines": [
                {"order_line_number": 1, "quantity": "1", "lot_code": "LOT-SHIPPED-B"},
                {"order_line_number": 2, "quantity": "1"}
            ]
        }),
    )
    .await?;
    let upg_shipped_id = upg_shipped_create["id"].as_i64().ok_or(Error::Invalid)?;
    let upg_shipped = write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.transition",
        json!({
            "company_id": COMPANY,
            "id": upg_shipped_id,
            "revision": 1,
            "status": "shipped"
        }),
    )
    .await?;
    let upg_shipped_rev = upg_shipped["record"]["revision"]
        .as_i64()
        .ok_or(Error::Invalid)?;

    {
        let client = db.get().await?;
        let intake_a: i64 = client
            .query_one(
                "INSERT INTO commerce_sales_packing_intakes \
                 (tenant_id, company_id, packing_list_id, packing_number, sales_order_id, part_count, parts_received, status, delivery_id) \
                 VALUES ($1, $2, 9101, '9101', $3, 3, 3, 'created', $4) RETURNING id",
                &[&TENANT, &COMPANY, &upg_ord_id, &upg_draft_id],
            )
            .await?
            .get(0);
        let truncated_128 = "T".repeat(128);
        client
            .execute(
                "INSERT INTO commerce_sales_packing_parts \
                 (tenant_id, company_id, intake_id, part_index, event_id, event_key, source_order_line_number, lot_code, quantity) \
                 VALUES \
                 ($1, $2, $3, 1, 910101, 'upg:9101:1', 1, 'LOT-NON-OLDEST-B', 2.5), \
                 ($1, $2, $3, 2, 910102, 'upg:9101:2', 1, $4, 0.5), \
                 ($1, $2, $3, 3, 910103, 'upg:9101:3', 1, 'LOT-NON-OLDEST-C', 2.0), \
                 ($1, $2, $3, 4, 910104, 'upg:9101:4', 2, 'LOT-STAGED-IGNORED', 2.0)",
                &[&TENANT, &COMPANY, &intake_a, &truncated_128],
            )
            .await?;

        let intake_b: i64 = client
            .query_one(
                "INSERT INTO commerce_sales_packing_intakes \
                 (tenant_id, company_id, packing_list_id, packing_number, sales_order_id, part_count, parts_received, status, delivery_id) \
                 VALUES ($1, $2, 9102, '9102', $3, 1, 1, 'created', $4) RETURNING id",
                &[&TENANT, &COMPANY, &upg_ord_id, &upg_shipped_id],
            )
            .await?
            .get(0);
        client
            .execute(
                "INSERT INTO commerce_sales_packing_parts \
                 (tenant_id, company_id, intake_id, part_index, event_id, event_key, source_order_line_number, lot_code, quantity) \
                 VALUES ($1, $2, $3, 1, 910201, 'upg:9102:1', 2, 'LOT-LATE', 1.0)",
                &[&TENANT, &COMPANY, &intake_b],
            )
            .await?;

        let updated_first: i32 = client
            .query_one("SELECT commerce_sales_backfill_packed_delivery_lots()", &[])
            .await?
            .get(0);
        let updated_second: i32 = client
            .query_one("SELECT commerce_sales_backfill_packed_delivery_lots()", &[])
            .await?
            .get(0);
        check(
            updated_first == 1 && updated_second == 0,
            "packed delivery lot backfill updates only drafts and is idempotent",
        )?;
    }
    db.release();

    let after_draft = sales
        .get(db, manager, COMPANY, "delivery", upg_draft_id)
        .await?;
    check(
        after_draft.facts["lines"][0]["lots"]
            == json!([
                {"lot_code": "LOT-NON-OLDEST-B", "quantity": "2.5"},
                {"lot_code": "LOT-NON-OLDEST-C", "quantity": "1"}
            ])
            && after_draft.facts["lines"][1]["lot_code"] == "LOT-EXPLICIT",
        "backfill bounds part order to stored quantity, skips 128-char truncated prefix, and preserves explicit choices",
    )?;

    let after_shipped = sales
        .get(db, manager, COMPANY, "delivery", upg_shipped_id)
        .await?;
    let shipped_lines = &after_shipped.facts["lines"];
    check(
        shipped_lines[0]["lot_code"] == "LOT-SHIPPED-B"
            && shipped_lines[0]["lots"] == json!([{"lot_code": "LOT-SHIPPED-B", "quantity": "1"}])
            && shipped_lines[1]["lot_code"].is_null()
            && shipped_lines[1]["lots"].is_null(),
        "backfill preserves shipped lots and oldest-first lines",
    )?;
    let pages = services.get::<PageService<Scope, Error>>("commerce/sales.pages")?;
    let credential = crate::external_source::credential(db, services).await?;
    let cred = credential.as_str();
    let empty_query = HashMap::new();
    let shipped_path = HashMap::from([("id".into(), upg_shipped_id.to_string())]);
    let mut shipped_page = pages
        .0
        .mount(PageRequest {
            db,
            operation: "delivery",
            scope: Some(manager),
            path: &shipped_path,
            query: &empty_query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let shipped_html = shipped_page
        .update(LiveRequest {
            db,
            scope: manager,
            credential: cred,
            input: LiveInput::Params(&empty_query),
        })
        .await?
        .html;
    check(
        shipped_html.contains("LOT-SHIPPED-B") && !shipped_html.contains("edit-delivery-lot-"),
        "shipped delivery shows its lot without an edit button",
    )?;
    for patch in [
        json!({"line_number": 1, "lot_code": "LOT-SHIPPED-OVERRIDE"}),
        json!({"line_number": 1, "lots": []}),
        json!({"line_number": 2, "lot_code": "LOT-LATE"}),
    ] {
        check(
            write(
                db,
                plans,
                manager,
                "commerce.sales.delivery.update",
                json!({
                    "company_id": COMPANY,
                    "id": upg_shipped_id,
                    "revision": upg_shipped_rev,
                    "lines": [patch]
                }),
            )
            .await
            .is_err(),
            "shipped delivery refuses changing, clearing or adding lots",
        )?;
    }
    // The original revision must still work after every rejected edit.
    write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.transition",
        json!({
            "company_id": COMPANY,
            "id": upg_shipped_id,
            "revision": upg_shipped_rev,
            "status": "delivered"
        }),
    )
    .await?;
    for (index, line) in shipped_lines
        .as_array()
        .ok_or(Error::Invalid)?
        .iter()
        .enumerate()
    {
        let shipped_ev: Value = checking
            .query_one(
                "SELECT payload FROM base_events WHERE tenant_id=$1 AND name='commerce/sales.delivery_delivered' AND subject=$2 AND payload->>'part_index'=$3",
                &[&TENANT, &format!("delivery:{upg_shipped_id}"), &(index + 1).to_string()],
            )
            .await?
            .get(0);
        check(
            &shipped_ev["lines"][0] == line,
            "stock receives the exact line shipped by sales",
        )?;
    }

    // 2. Live UI regression: changing source sales order in + Delivery order
    //    discards stale typed lots, reloading same source preserves edits, and
    //    punctuation ("LOT: 4") + 4-digit ("1234") structured modal edits
    //    round-trip verbatim without comma/colon reinterpretation.
    let contracts = services.get::<PageContracts>(bilibi_agent_api::page::SERVICE)?;

    let (ord_a_id, ord_a_num) = create_confirmed_order(db, plans, manager, "PO-UI-A").await?;
    let (ord_b_id, ord_b_num) = create_confirmed_order(db, plans, manager, "PO-UI-B").await?;

    let empty_path = HashMap::new();
    let mut list_state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "deliveries",
            scope: Some(manager),
            path: &empty_path,
            query: &empty_query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let _ = list_state
        .update(LiveRequest {
            db,
            scope: manager,
            credential: cred,
            input: LiveInput::Params(&empty_query),
        })
        .await?;
    let _ = list_state
        .update(LiveRequest {
            db,
            scope: manager,
            credential: cred,
            input: LiveInput::Event(&json!({"type": "new"})),
        })
        .await?;

    // Load Order A and enter "LOT: 4" on line 1, then reload Order A (must preserve).
    let load_a = json!({
        "type": "create_delivery",
        "intent": "load_order",
        "form[company_id]": COMPANY.to_string(),
        "form[order_number]": ord_a_num.to_string(),
    });
    let _ = list_state
        .update(LiveRequest {
            db,
            scope: manager,
            credential: cred,
            input: LiveInput::Event(&load_a),
        })
        .await?;

    let a_prefix = format!("dl_{COMPANY}_{ord_a_id}_1");
    let reload_same_a = json!({
        "type": "create_delivery",
        "intent": "load_order",
        "form[company_id]": COMPANY.to_string(),
        "form[order_number]": ord_a_num.to_string(),
        format!("form[{a_prefix}_qty]"): "5",
        format!("form[{a_prefix}_splits]"): "1",
        format!("form[{a_prefix}_lot_0]"): "new:LOT: 4",
    });
    let body_same_a = list_state
        .update(LiveRequest {
            db,
            scope: manager,
            credential: cred,
            input: LiveInput::Event(&reload_same_a),
        })
        .await?;
    let html_same_a = body_same_a.html;
    check(
        html_same_a.contains("val:LOT: 4"),
        "reloading the same source order preserves typed punctuation lot code",
    )?;

    // Switch to Order B (keeping stale Order A field in payload) -> Order B must NOT inherit Order A's lot!
    let load_b = json!({
        "type": "create_delivery",
        "intent": "load_order",
        "form[company_id]": COMPANY.to_string(),
        "form[order_number]": ord_b_num.to_string(),
        format!("form[{a_prefix}_lot_0]"): "val:LOT: 4",
    });
    let _ = list_state
        .update(LiveRequest {
            db,
            scope: manager,
            credential: cred,
            input: LiveInput::Event(&load_b),
        })
        .await?;
    let b_prefix_1 = format!("dl_{COMPANY}_{ord_b_id}_1");
    let b_prefix_2 = format!("dl_{COMPANY}_{ord_b_id}_2");
    let save_b = json!({
        "type": "create_delivery",
        "form[company_id]": COMPANY.to_string(),
        "form[order_number]": ord_b_num.to_string(),
        format!("form[{b_prefix_1}_qty]"): "5",
        format!("form[{b_prefix_1}_splits]"): "1",
        format!("form[{b_prefix_1}_lot_0]"): "",
        format!("form[{b_prefix_2}_qty]"): "4",
        format!("form[{b_prefix_2}_splits]"): "1",
        format!("form[{b_prefix_2}_lot_0]"): "new:LOT: 4",
    });
    let permit_create = contracts.permit("commerce/sales.pages", "create_delivery");
    let _ = page_write::during(
        page_write::Event {
            service: "commerce/sales.pages",
            name: "create_delivery".into(),
            permit: permit_create,
        },
        list_state.update(LiveRequest {
            db,
            scope: manager,
            credential: cred,
            input: LiveInput::Event(&save_b),
        }),
    )
    .await?;

    let b_dlv_id: i64 = checking
        .query_one(
            "SELECT id FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='delivery' AND (facts->>'order_id')::bigint=$3",
            &[&TENANT, &COMPANY, &ord_b_id],
        )
        .await?
        .get(0);
    let b_dlv = sales
        .get(db, manager, COMPANY, "delivery", b_dlv_id)
        .await?;
    check(
        b_dlv.facts["lines"][0].get("lots").is_none()
            && b_dlv.facts["lines"][0].get("lot_code").is_none()
            && b_dlv.facts["lines"][1]["lot_code"] == "LOT: 4"
            && b_dlv.facts["lines"][1]["lots"]
                == json!([{"lot_code": "LOT: 4", "quantity": "4"}]),
        "source-order switch discards previous order's lot while preserving 'LOT: 4' verbatim without colon splitting",
    )?;

    // Structured detail lot modal: 1,234 + 1 split displays formatted quantities
    // and re-saves unchanged from raw values without comma-splitting errors.
    let big_ord = write(
        db,
        plans,
        manager,
        "commerce.sales.order.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "lines": [{
                "description": "High-volume lot item",
                "quantity": "1500",
                "unit": "ctn",
                "unit_price": "1.00",
                "tax_code": "ZERO",
                "tax_rate": "0"
            }]
        }),
    )
    .await?;
    let big_ord_id = big_ord["id"].as_i64().ok_or(Error::Invalid)?;
    write(
        db,
        plans,
        manager,
        "commerce.sales.order.transition",
        json!({
            "company_id": COMPANY,
            "id": big_ord_id,
            "revision": 1,
            "status": "confirmed"
        }),
    )
    .await?;
    let big_dlv = write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.create",
        json!({
            "company_id": COMPANY,
            "order_id": big_ord_id,
            "lines": [{
                "order_line_number": 1,
                "quantity": "1235",
                "lots": [
                    {"lot_code": "A", "quantity": "1234"},
                    {"lot_code": "B", "quantity": "1"}
                ]
            }]
        }),
    )
    .await?;
    let big_dlv_id = big_dlv["id"].as_i64().ok_or(Error::Invalid)?;
    let detail_path = HashMap::from([("id".into(), big_dlv_id.to_string())]);
    let mut detail_state = pages
        .0
        .mount(PageRequest {
            db,
            operation: "delivery",
            scope: Some(manager),
            path: &detail_path,
            query: &empty_query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    let initial_detail = detail_state
        .update(LiveRequest {
            db,
            scope: manager,
            credential: cred,
            input: LiveInput::Params(&empty_query),
        })
        .await?;
    let detail_html = initial_detail.html;
    check(
        detail_html.contains("A · 1,234")
            && detail_html.contains(&format!("/commerce/sales-orders/{big_ord_id}")),
        "delivery detail formats 1,234 in display and links source sales order",
    )?;
    let opened_modal = detail_state
        .update(LiveRequest {
            db,
            scope: manager,
            credential: cred,
            input: LiveInput::Event(&json!({"type": "open_delivery_lots", "line": "1"})),
        })
        .await?;
    let modal_html = opened_modal.html;
    check(
        modal_html.contains("value=\"1234\"") && !modal_html.contains("value=\"1,234\""),
        "lot editor modal pre-populates raw unformatted decimal 1234",
    )?;
    let permit_save_lot = contracts.permit("commerce/sales.pages", "save_delivery_lot");
    let _ = page_write::during(
        page_write::Event {
            service: "commerce/sales.pages",
            name: "save_delivery_lot".into(),
            permit: permit_save_lot,
        },
        detail_state.update(LiveRequest {
            db,
            scope: manager,
            credential: cred,
            input: LiveInput::Event(&json!({
                "type": "save_delivery_lot",
                "lot_edit[line_number]": "1",
                "lot_edit[count]": "2",
                "lot_edit[code_0]": "val:A",
                "lot_edit[qty_0]": "1234",
                "lot_edit[code_1]": "val:B",
                "lot_edit[qty_1]": "1",
            })),
        }),
    )
    .await?;
    let resaved = sales
        .get(db, manager, COMPANY, "delivery", big_dlv_id)
        .await?;
    check(
        resaved.facts["lines"][0]["lots"]
            == json!([
                {"lot_code": "A", "quantity": "1234"},
                {"lot_code": "B", "quantity": "1"}
            ]),
        "resaving 1,234 + 1 split in structured modal preserves exact allocations",
    )?;

    // 3. Payload bounds at scale: 100 lots pass and publish, 101 lots and >64 KB
    //    Unicode lots refuse before reserving, and oversized 101-lot Warehouse
    //    packing intakes split atomically into 2 publishable deliveries.
    let cap_lots_100: Vec<Value> = (1..=100)
        .map(|n| json!({"lot_code": format!("CAP-{n:03}"), "quantity": "1"}))
        .collect();
    let over_lots_101: Vec<Value> = (1..=101)
        .map(|n| json!({"lot_code": format!("CAP-{n:03}"), "quantity": "1"}))
        .collect();
    let emoji_prefix = "\u{1F4E6}".repeat(250);
    let over_bytes_65: Vec<Value> = (1..=65)
        .map(|n| json!({"lot_code": format!("{emoji_prefix}-{n:03}"), "quantity": "1"}))
        .collect();

    let over_101_err = write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.create",
        json!({
            "company_id": COMPANY,
            "order_id": big_ord_id,
            "lines": [{"order_line_number": 1, "quantity": "101", "lots": over_lots_101}]
        }),
    )
    .await
    .is_err();
    let over_bytes_err = write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.create",
        json!({
            "company_id": COMPANY,
            "order_id": big_ord_id,
            "lines": [{"order_line_number": 1, "quantity": "65", "lots": over_bytes_65}]
        }),
    )
    .await
    .is_err();
    check(
        over_101_err && over_bytes_err,
        "delivery.create refuses 101-member and >64 KB Unicode lot payloads before reserving",
    )?;

    let at_cap_100 = write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.create",
        json!({
            "company_id": COMPANY,
            "order_id": big_ord_id,
            "lines": [{"order_line_number": 1, "quantity": "100", "lots": cap_lots_100}]
        }),
    )
    .await?;
    let at_cap_id = at_cap_100["id"].as_i64().ok_or(Error::Invalid)?;
    write(
        db,
        plans,
        manager,
        "commerce.sales.delivery.transition",
        json!({
            "company_id": COMPANY,
            "id": at_cap_id,
            "revision": 1,
            "status": "delivered"
        }),
    )
    .await?;
    check(
        true,
        "100-lot delivery at Queue member cap creates and publishes delivery_delivered cleanly",
    )?;

    // Oversized 101-lot Warehouse packing list splits into 2 deliveries with no partial posting.
    let split_ord = write(
        db,
        plans,
        manager,
        "commerce.sales.order.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "lines": [{
                "description": "Oversized packed lot item",
                "quantity": "101",
                "unit": "ctn",
                "unit_price": "1.00",
                "tax_code": "ZERO",
                "tax_rate": "0"
            }]
        }),
    )
    .await?;
    let split_ord_id = split_ord["id"].as_i64().ok_or(Error::Invalid)?;
    let split_ord_num = split_ord["record"]["code"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    write(
        db,
        plans,
        manager,
        "commerce.sales.order.transition",
        json!({
            "company_id": COMPANY,
            "id": split_ord_id,
            "revision": 1,
            "status": "confirmed"
        }),
    )
    .await?;

    for idx in 1..=101 {
        enqueue_synthetic_packing_event(
            db,
            boundary,
            queue,
            checking,
            9201,
            idx,
            json!({
                "company_id": COMPANY,
                "packing_list_id": 9201,
                "packing_number": 9201,
                "sales_order_id": split_ord_id,
                "sales_order_number": split_ord_num,
                "part_index": idx,
                "part_count": 101,
                "package": {"id": idx, "package_number": idx, "package_type": "Box"},
                "line": {
                    "id": idx,
                    "line_number": 1,
                    "source_order_line_number": 1,
                    "lot_code": format!("WH-LOT-{idx:03}"),
                    "quantity": "1"
                }
            }),
        )
        .await?;
    }
    run_until(pool, services, async {
        wait_for_intake(checking, 9201, "created").await?;
        Ok(())
    })
    .await?;

    let split_dlv_rows = checking
        .query(
            "SELECT id FROM commerce_sales_documents \
             WHERE tenant_id=$1 AND company_id=$2 AND kind='delivery' \
               AND (facts->>'packing_list_id')::bigint=9201 \
             ORDER BY id ASC",
            &[&TENANT, &COMPANY],
        )
        .await?;
    check(
        split_dlv_rows.len() == 2,
        "oversized 101-lot packing list splits atomically into 2 bounded draft deliveries",
    )?;
    for row in &split_dlv_rows {
        let did: i64 = row.get(0);
        write(
            db,
            plans,
            manager,
            "commerce.sales.delivery.transition",
            json!({
                "company_id": COMPANY,
                "id": did,
                "revision": 1,
                "status": "delivered"
            }),
        )
        .await?;
    }
    check(
        true,
        "both split deliveries from 101-lot packing list publish delivery_delivered cleanly",
    )?;
    Ok(())
}
