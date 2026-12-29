//! End-to-end proof for Worksheet `data-row-meta` rendering and `save_grid_lines`
//! `product_id` preservation, pasted-over unlinking, tenant validation, and empty-lines clearing.
use crate::{check, write, COMPANY};
use bilibi_agent_api::{page::PageContracts, plans::Plans};
use bilibi_commerce_sales::Sales;
use bilibi_database::{page_write, Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use serde_json::{json, Value};
use std::collections::HashMap;

async fn send_grid_lines(
    pages: &PageService<Scope, Error>,
    contracts: &PageContracts,
    db: &mut Db,
    scope: &Scope,
    credential: &str,
    operation: &'static str,
    record_id: i64,
    rows_json: &str,
    then_close: bool,
) -> Result<String> {
    let path = HashMap::from([("id".into(), record_id.to_string())]);
    let query = HashMap::new();
    let mut state = pages
        .0
        .mount(PageRequest {
            db,
            operation,
            scope: Some(scope),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .ok_or(Error::Internal)?;
    // Initial load so `DocState.record` is populated just like a mounted live socket.
    let initial = state
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Params(&query),
        })
        .await?;
    let revision = initial
        .html
        .split_once("data-grid-revision=\"")
        .and_then(|(_, tail)| tail.split_once('"'))
        .map(|(value, _)| value)
        .ok_or(Error::Invalid)?;
    let event = json!({
        "revision": revision,
        "type": "save_grid_lines",
        "rows": rows_json,
    });
    let permit = contracts.permit("commerce/sales.pages", "save_grid_lines");
    let body = page_write::during(
        page_write::Event {
            service: "commerce/sales.pages",
            name: "save_grid_lines".into(),
            permit,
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
        body.events
            == vec![(
                "worksheet-save",
                json!({"id":"document-lines", "saved": !has_flash_error(&body.html)}),
            )],
        "worksheet reports this save's outcome on its own reply",
    )?;
    if !then_close {
        return Ok(body.html);
    }
    let close = json!({"type": "close"});
    let closed = state
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Event(&close),
        })
        .await?;
    check(
        closed.events.is_empty(),
        "closing a dialog never repeats a save result",
    )?;
    Ok(closed.html)
}

fn extract_first_row_meta(html: &str) -> Option<Value> {
    let (_, rest) = html.split_once("data-row-meta=\"")?;
    let (raw, _) = rest.split_once('"')?;
    let decoded = raw
        .replace("&#34;", "\"")
        .replace("&quot;", "\"")
        .replace("&#x27;", "'")
        .replace("&#39;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    serde_json::from_str(&decoded).ok()
}

fn has_flash_error(html: &str) -> bool {
    html.contains("Some line values could not be saved")
        || html.contains("This record was not found")
        || html.contains("Choose a valid record")
        || html.contains("cannot use this record")
}

pub(crate) async fn run(
    db: &mut Db,
    services: &Services,
    plans: &Plans,
    sales: &Sales,
    checking: &bilibi_walkthrough_fixture::Checking,
    manager: &Scope,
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
    let credential = login.token;

    // 1. Create active and retired products in tenant 1, plus a product in tenant 2.
    let prod_created = write(
        db,
        plans,
        manager,
        "core.product.create",
        json!({
            "code": "WS-WIDGET",
            "name": "Worksheet Widget Alpha",
            "kind": "goods",
            "base_unit": "pcs"
        }),
    )
    .await?;
    let prod_id = prod_created["id"].as_i64().ok_or(Error::Invalid)?;
    let prod_id_str = prod_id.to_string();

    let retired_created = write(
        db,
        plans,
        manager,
        "core.product.create",
        json!({
            "code": "WS-RETIRED",
            "name": "Retired Worksheet Item",
            "kind": "goods",
            "base_unit": "pcs"
        }),
    )
    .await?;
    let retired_id = retired_created["id"].as_i64().ok_or(Error::Invalid)?;
    let retired_ver = retired_created["version"].as_i64().unwrap_or(1);
    write(
        db,
        plans,
        manager,
        "core.product.update",
        json!({
            "id": retired_id,
            "version": retired_ver,
            "patch": { "status": "retired" }
        }),
    )
    .await?;

    let other_tenant_prod_id: i64 = checking
        .query_one(
            "INSERT INTO core_products(tenant_id, code, name, kind, base_unit, status) \
             VALUES(2, 'T2-WIDGET', 'Other Tenant Widget', 'goods', 'pcs', 'active') \
             RETURNING id",
            &[],
        )
        .await?
        .get(0);

    // 2. Create a draft quotation with a product-linked line.
    let quote_created = write(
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
            "reference": "WS-META-Q",
            "prices_include_tax": true,
            "lines": [{
                "product_id": prod_id,
                "description": "Worksheet Widget Alpha",
                "quantity": "1",
                "unit": "pcs",
                "unit_price": "1.005",
                "tax_code": "SST8",
                "tax_rate": "8"
            }]
        }),
    )
    .await?;
    let quote_id = quote_created["id"].as_i64().ok_or(Error::Invalid)?;

    // 3. Rendered detail page emits `data-row-meta` with `product_id` and `product_description`.
    let path = HashMap::from([("id".into(), quote_id.to_string())]);
    let query = HashMap::new();
    let rendered = pages
        .0
        .render(PageRequest {
            db,
            operation: "quotation",
            scope: Some(manager),
            path: &path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .html;
    let facts = &quote_created["record"]["facts"];
    let formulas = rendered
        .split_once("quantity * unit_price")
        .and_then(|(_, rest)| rest.split_once("total * tax_rate / (100 + tax_rate)"))
        .is_some_and(|(_, rest)| rest.contains("total - tax_total"));
    check(
        formulas
            && facts["total"] == "1.01"
            && facts["tax_total"] == "0.07"
            && facts["subtotal"] == "0.94",
        "inclusive worksheet rounds gross, then tax, then subtracts as on the saved quotation",
    )?;
    let rendered_meta = extract_first_row_meta(&rendered);
    check(
        rendered_meta.as_ref().is_some_and(|meta| {
            meta["product_id"].as_str() == Some(prod_id_str.as_str())
                && meta["product_description"].as_str() == Some("Worksheet Widget Alpha")
        }) && rendered.contains("data-min-rows=\"0\"")
            && rendered.contains("data-places=\"2\"")
            && !rendered.contains("NONE 0%"),
        "draft quotation worksheet renders data-row-meta with product_id and product_description (and min_rows=0, the currency's decimal places, no mounted tax-code strip)",
    )?;

    // 4. Editing quantity, unit_price, and adding a multiline note keeps `product_id` & `product_code`.
    let edit_rows = json!([{
        "description": "Worksheet Widget Alpha\nBlue anodized finish",
        "quantity": "5",
        "unit": "pcs",
        "unit_price": "30.00",
        "tax_code": "ZERO",
        "tax_rate": "0",
        "_meta": {
            "product_id": prod_id_str,
            "product_description": "Worksheet Widget Alpha"
        }
    }])
    .to_string();
    let html = send_grid_lines(
        &pages,
        &contracts,
        db,
        manager,
        &credential,
        "quotation",
        quote_id,
        &edit_rows,
        false,
    )
    .await?;
    let q = sales
        .get(db, manager, COMPANY, "quotation", quote_id)
        .await?;
    let lines = q.facts["lines"].as_array().ok_or(Error::Invalid)?;
    check(
        !has_flash_error(&html)
            && lines.len() == 1
            && lines[0]["product_id"].as_i64() == Some(prod_id)
            && lines[0]["product_code"].as_str() == Some("WS-WIDGET")
            && lines[0]["quantity"].as_str() == Some("5")
            && lines[0]["unit_price"].as_str() == Some("30.00")
            && lines[0]["description"].as_str()
                == Some("Worksheet Widget Alpha\nBlue anodized finish"),
        "save_grid_lines preserves product_id and product_code across qty, price, and multiline note edits",
    )?;

    // 4b. A refused price stays in the grid as typed, with its message.
    let refused_rows = edit_rows.replace("30.00", "30.12555");
    let html = send_grid_lines(
        &pages,
        &contracts,
        db,
        manager,
        &credential,
        "quotation",
        quote_id,
        &refused_rows,
        true,
    )
    .await?;
    let kept = sales
        .get(db, manager, COMPANY, "quotation", quote_id)
        .await?;
    check(
        has_flash_error(&html)
            && html.contains("Enter a price of zero or more, with up to four decimals.")
            && html.contains("value=\"30.12555\"")
            && extract_first_row_meta(&html)
                .is_some_and(|meta| meta["product_id"].as_str() == Some(prod_id_str.as_str()))
            && kept.revision == q.revision
            && kept.facts["lines"][0]["unit_price"].as_str() == Some("30.00"),
        "a refused grid price stays as typed after closing a dialog, says why and saves nothing",
    )?;

    // 5. Duplicated row preserves `product_id`; newly added row without `_meta` has `product_id: null`.
    let dup_and_new_rows = json!([
        {
            "description": "Worksheet Widget Alpha",
            "quantity": "5",
            "unit": "pcs",
            "unit_price": "30.00",
            "tax_code": "ZERO",
            "tax_rate": "0",
            "_meta": {
                "product_id": prod_id_str,
                "product_description": "Worksheet Widget Alpha"
            }
        },
        {
            "description": "Worksheet Widget Alpha",
            "quantity": "3",
            "unit": "pcs",
            "unit_price": "28.00",
            "tax_code": "ZERO",
            "tax_rate": "0",
            "_meta": {
                "product_id": prod_id_str,
                "product_description": "Worksheet Widget Alpha"
            }
        },
        {
            "description": "On-site installation",
            "quantity": "1",
            "unit": "job",
            "unit_price": "150.00",
            "tax_code": "ZERO",
            "tax_rate": "0"
        }
    ])
    .to_string();
    let html = send_grid_lines(
        &pages,
        &contracts,
        db,
        manager,
        &credential,
        "quotation",
        quote_id,
        &dup_and_new_rows,
        false,
    )
    .await?;
    let q = sales
        .get(db, manager, COMPANY, "quotation", quote_id)
        .await?;
    let lines = q.facts["lines"].as_array().ok_or(Error::Invalid)?;
    check(
        !has_flash_error(&html)
            && lines.len() == 3
            && lines[0]["product_id"].as_i64() == Some(prod_id)
            && lines[1]["product_id"].as_i64() == Some(prod_id)
            && lines[2]["product_id"].is_null()
            && lines[2]["product_code"].is_null(),
        "duplicated row keeps product_id while new row without _meta stays unlinked",
    )?;

    // 6. Pasting or retyping a different item over a linked row drops the stale `product_id`.
    let pasted_over_rows = json!([{
        "description": "Custom Steel Plate 12mm",
        "quantity": "4",
        "unit": "pcs",
        "unit_price": "95.00",
        "tax_code": "ZERO",
        "tax_rate": "0",
        "_meta": {
            "product_id": prod_id_str,
            "product_description": "Worksheet Widget Alpha"
        }
    }])
    .to_string();
    let html = send_grid_lines(
        &pages,
        &contracts,
        db,
        manager,
        &credential,
        "quotation",
        quote_id,
        &pasted_over_rows,
        false,
    )
    .await?;
    let q = sales
        .get(db, manager, COMPANY, "quotation", quote_id)
        .await?;
    let lines = q.facts["lines"].as_array().ok_or(Error::Invalid)?;
    check(
        !has_flash_error(&html)
            && lines.len() == 1
            && lines[0]["description"].as_str() == Some("Custom Steel Plate 12mm")
            && lines[0]["product_id"].is_null()
            && lines[0]["product_code"].is_null(),
        "pasting or retyping a different item over a linked row unlinks the stale product_id",
    )?;

    // 7. Undoing back to the original description restores `product_id`.
    let undo_rows = json!([{
        "description": "Worksheet Widget Alpha",
        "quantity": "2",
        "unit": "pcs",
        "unit_price": "25.00",
        "tax_code": "ZERO",
        "tax_rate": "0",
        "_meta": {
            "product_id": prod_id_str,
            "product_description": "Worksheet Widget Alpha"
        }
    }])
    .to_string();
    let html = send_grid_lines(
        &pages,
        &contracts,
        db,
        manager,
        &credential,
        "quotation",
        quote_id,
        &undo_rows,
        false,
    )
    .await?;
    let q = sales
        .get(db, manager, COMPANY, "quotation", quote_id)
        .await?;
    let lines = q.facts["lines"].as_array().ok_or(Error::Invalid)?;
    check(
        !has_flash_error(&html)
            && lines.len() == 1
            && lines[0]["product_id"].as_i64() == Some(prod_id)
            && lines[0]["product_code"].as_str() == Some("WS-WIDGET"),
        "undoing a pasted-over edit back to the original item restores product_id",
    )?;
    let rev_before_forged = q.revision;

    // 8. Forged, malformed, retired, and cross-tenant `product_id` values in `_meta` are refused.
    for (label, bad_pid) in [
        ("non-existent product_id", "9999999".to_owned()),
        ("malformed product_id", "not-an-id".to_owned()),
        ("zero product_id", "0".to_owned()),
        ("cross-tenant product_id", other_tenant_prod_id.to_string()),
        ("retired product_id", retired_id.to_string()),
    ] {
        let forged_rows = json!([{
            "description": "Worksheet Widget Alpha",
            "quantity": "1",
            "unit": "pcs",
            "unit_price": "10.00",
            "tax_code": "ZERO",
            "tax_rate": "0",
            "_meta": {
                "product_id": bad_pid,
                "product_description": "Worksheet Widget Alpha"
            }
        }])
        .to_string();
        let html = send_grid_lines(
            &pages,
            &contracts,
            db,
            manager,
            &credential,
            "quotation",
            quote_id,
            &forged_rows,
            false,
        )
        .await?;
        let after = sales
            .get(db, manager, COMPANY, "quotation", quote_id)
            .await?;
        let after_lines = after.facts["lines"].as_array().ok_or(Error::Invalid)?;
        check(
            has_flash_error(&html)
                && after.revision == rev_before_forged
                && after_lines.len() == 1
                && after_lines[0]["product_id"].as_i64() == Some(prod_id),
            &format!("save_grid_lines refuses {label} in _meta without modifying stored lines"),
        )?;
    }

    // 9. Malformed rows JSON is refused with Error::Invalid and never wipes stored lines.
    let malformed = send_grid_lines(
        &pages,
        &contracts,
        db,
        manager,
        &credential,
        "quotation",
        quote_id,
        "{not-json",
        false,
    )
    .await;
    let after_malformed = sales
        .get(db, manager, COMPANY, "quotation", quote_id)
        .await?;
    check(
        matches!(malformed, Err(Error::Invalid))
            && after_malformed.revision == rev_before_forged
            && after_malformed.facts["lines"]
                .as_array()
                .is_some_and(|l| l.len() == 1),
        "malformed rows JSON returns Error::Invalid and leaves stored lines intact",
    )?;

    // 10. Deleting every line (`rows: "[]"`) saves cleanly and empties stored lines.
    let html = send_grid_lines(
        &pages,
        &contracts,
        db,
        manager,
        &credential,
        "quotation",
        quote_id,
        "[]",
        false,
    )
    .await?;
    let cleared = sales
        .get(db, manager, COMPANY, "quotation", quote_id)
        .await?;
    check(
        !has_flash_error(&html)
            && cleared.facts["lines"]
                .as_array()
                .is_some_and(Vec::is_empty)
            && cleared.facts["total"].as_str() == Some("0.00"),
        "deleting every line in the worksheet saves lines: [] instead of silently keeping old lines",
    )?;

    // 11. Draft sales order also preserves `product_id` through `save_grid_lines`.
    let order_created = write(
        db,
        plans,
        manager,
        "commerce.sales.order.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "currency_code": "MYR",
            "reference": "WS-META-SO",
            "lines": [{
                "product_id": prod_id,
                "description": "Worksheet Widget Alpha",
                "quantity": "1",
                "unit": "pcs",
                "unit_price": "25.00",
                "tax_code": "ZERO",
                "tax_rate": "0"
            }]
        }),
    )
    .await?;
    let order_id = order_created["id"].as_i64().ok_or(Error::Invalid)?;
    let order_rows = json!([{
        "description": "Worksheet Widget Alpha",
        "quantity": "4",
        "unit": "pcs",
        "unit_price": "24.50",
        "tax_code": "ZERO",
        "tax_rate": "0",
        "_meta": {
            "product_id": prod_id_str,
            "product_description": "Worksheet Widget Alpha"
        }
    }])
    .to_string();
    let html = send_grid_lines(
        &pages,
        &contracts,
        db,
        manager,
        &credential,
        "order",
        order_id,
        &order_rows,
        false,
    )
    .await?;
    let so = sales.get(db, manager, COMPANY, "order", order_id).await?;
    let so_lines = so.facts["lines"].as_array().ok_or(Error::Invalid)?;
    check(
        !has_flash_error(&html)
            && so_lines.len() == 1
            && so_lines[0]["product_id"].as_i64() == Some(prod_id)
            && so_lines[0]["product_code"].as_str() == Some("WS-WIDGET")
            && so_lines[0]["quantity"].as_str() == Some("4")
            && so_lines[0]["unit_price"].as_str() == Some("24.50"),
        "draft sales order save_grid_lines preserves product_id and product_code",
    )?;

    // Also verify clearing all cells in the remaining order row empties lines cleanly.
    let blank_row = json!([{
        "description": "",
        "quantity": "",
        "unit": "",
        "unit_price": "",
        "tax_code": "",
        "tax_rate": ""
    }])
    .to_string();
    let html = send_grid_lines(
        &pages,
        &contracts,
        db,
        manager,
        &credential,
        "order",
        order_id,
        &blank_row,
        false,
    )
    .await?;
    let so_cleared = sales.get(db, manager, COMPANY, "order", order_id).await?;
    check(
        !has_flash_error(&html)
            && so_cleared.facts["lines"]
                .as_array()
                .is_some_and(Vec::is_empty)
            && so_cleared.facts["total"].as_str() == Some("0.00"),
        "clearing all cells in the last row saves lines: [] cleanly",
    )?;

    Ok(())
}
