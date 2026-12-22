//! End-to-end proof for `commerce.sales.quotation.duplicate` and
//! `commerce.sales.order.copy_to_quotation` (MCP, facade methods, `$ref` plan
//! chaining, and UI live actions): copying from any status, preserving active
//! products & unlinking retired products, customer/contact/company/date/reference
//! overrides, `customer_name` storage & search, and security.
use crate::{check, write, Held, COMPANY, TENANT};
use bilibi_agent_api::{
    page::PageContracts,
    plans::{PlannedOperation, Plans},
    Registry,
};
use bilibi_commerce_sales::Sales;
use bilibi_database::{page_write, Db, Error, MutationBoundary, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::Scope;
use bilibi_ui::page::{LiveInput, LiveRequest, PageRequest, PageService};
use serde_json::json;
use std::collections::HashMap;

async fn trigger_ui_copy(
    pages: &PageService<Scope, Error>,
    contracts: &PageContracts,
    db: &mut Db,
    scope: &Scope,
    credential: &str,
    operation: &'static str,
    event_name: &'static str,
    record_id: i64,
) -> Result<(String, Option<String>)> {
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
    let _ = state
        .update(LiveRequest {
            db,
            scope,
            credential,
            input: LiveInput::Params(&query),
        })
        .await?;
    let event = json!({ "type": event_name });
    let permit = contracts.permit("commerce/sales.pages", event_name);
    let body = page_write::during(
        page_write::Event {
            service: "commerce/sales.pages",
            name: event_name.into(),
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
    Ok((body.html, body.redirect))
}

pub(crate) async fn run(
    db: &mut Db,
    services: &Services,
    registry: &Registry,
    plans: &Plans,
    sales: &Sales,
    boundary: &MutationBoundary,
    checking: &bilibi_walkthrough_fixture::Checking,
    manager: &Scope,
    outsider: &Scope,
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

    // 1. Describe exposes `creates` for `$ref` chaining, and QUOTATION_GUIDE mentions duplicate.
    {
        let client = db.get().await?;
        let described = registry
            .describe(&**client, manager, "commerce.sales.quotation.duplicate")
            .await
            .map_err(|error| {
                eprintln!("FAILED: describe commerce.sales.quotation.duplicate: {error:?}");
                Error::Invalid
            })?;
        check(
            described["creates"]
                == json!({"kind": "commerce.sales.quotation", "id_pointer": "/id"}),
            "describe commerce.sales.quotation.duplicate reports creates kind with /id pointer",
        )?;
        let order_copy_described = registry
            .describe(&**client, manager, "commerce.sales.order.copy_to_quotation")
            .await
            .map_err(|error| {
                eprintln!("FAILED: describe commerce.sales.order.copy_to_quotation: {error:?}");
                Error::Invalid
            })?;
        check(
            order_copy_described["creates"]
                == json!({"kind": "commerce.sales.quotation", "id_pointer": "/id"}),
            "describe commerce.sales.order.copy_to_quotation reports creates kind with /id pointer",
        )?;
        let guide = registry
            .guide(&**client, manager, "commerce.sales.quotation")
            .await
            .map_err(|_| Error::Invalid)?;
        let guide_body = guide["body"].as_str().unwrap_or("");
        check(
            guide_body.contains("commerce.sales.quotation.duplicate")
                && guide_body.contains("commerce.sales.order.copy_to_quotation"),
            "quotation guide documents quotation.duplicate and order.copy_to_quotation",
        )?;
    }
    db.release();

    // 2. Seed products (one active, one soon-to-be-retired), payment term, and a second customer.
    let active_prod = write(
        db,
        plans,
        manager,
        "core.product.create",
        json!({
            "code": "DUP-ACTIVE",
            "name": "Duplicate Active Valve",
            "kind": "goods",
            "base_unit": "pcs"
        }),
    )
    .await?;
    let active_prod_id = active_prod["id"].as_i64().ok_or(Error::Invalid)?;

    let retired_prod = write(
        db,
        plans,
        manager,
        "core.product.create",
        json!({
            "code": "DUP-RETIRED",
            "name": "Duplicate Soon-Retired Seal",
            "kind": "goods",
            "base_unit": "pcs"
        }),
    )
    .await?;
    let retired_prod_id = retired_prod["id"].as_i64().ok_or(Error::Invalid)?;
    let retired_prod_ver = retired_prod["version"].as_i64().unwrap_or(1);

    write(
        db,
        plans,
        manager,
        "commerce.sales.payment_term.create",
        json!({
            "company_id": COMPANY,
            "code": "DUPNET30",
            "description": "Net 30 days",
            "rule_kind": "net_days",
            "net_days": 30
        }),
    )
    .await?;

    let customer_a_id: i64 = checking
        .query_one(
            "SELECT id FROM companies WHERE tenant_id=$1 AND code='company_002'",
            &[&TENANT],
        )
        .await?
        .get(0);
    let contact_a_id: i64 = match checking
        .query_opt(
            "SELECT person_id FROM person_affiliations \
             WHERE tenant_id=$1 AND organisation_id=$2 AND unlinked_at IS NULL \
             ORDER BY person_id LIMIT 1",
            &[&TENANT, &customer_a_id],
        )
        .await?
    {
        Some(row) => row.get(0),
        None => {
            let created = write(
                db,
                plans,
                manager,
                "core.affiliation.contact.create",
                json!({
                    "name": "Duplicate Contact A",
                    "organisation_id": customer_a_id
                }),
            )
            .await?;
            created["person_id"].as_i64().ok_or(Error::Invalid)?
        }
    };

    let customer_b = write(
        db,
        plans,
        manager,
        "core.company.create",
        json!({
            "code": "DUP-CUST-B",
            "name": "Duplicate Target Customer B"
        }),
    )
    .await?;
    let customer_b_id = customer_b["record"]["id"]
        .as_i64()
        .or_else(|| customer_b["id"].as_i64())
        .ok_or_else(|| {
            eprintln!("FAILED: core.company.create returned {customer_b}");
            Error::Invalid
        })?;

    let person_customer = write(
        db,
        plans,
        manager,
        "core.person.create",
        json!({
            "name": "Duplicate Person Buyer",
            "kind": "human"
        }),
    )
    .await?;
    let person_customer_id = person_customer["id"]
        .as_i64()
        .or_else(|| person_customer["record"]["id"].as_i64())
        .ok_or_else(|| {
            eprintln!("FAILED: core.person.create returned {person_customer}");
            Error::Invalid
        })?;

    // 3. Create a source quotation with active + soon-retired product + typed line, then send it.
    let src_created = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "company_002",
            "contact_id": contact_a_id,
            "currency_code": "MYR",
            "valid_until": "2999-12-31",
            "reference": "DUP-SRC-001",
            "incoterm_code": "FOB",
            "payment_term_code": "DUPNET30",
            "lines": [
                {
                    "product_id": active_prod_id,
                    "description": "Duplicate Active Valve",
                    "quantity": "3",
                    "unit": "pcs",
                    "unit_price": "40.00",
                    "tax_code": "ZERO",
                    "tax_rate": "0"
                },
                {
                    "product_id": retired_prod_id,
                    "description": "Duplicate Soon-Retired Seal",
                    "quantity": "2",
                    "unit": "pcs",
                    "unit_price": "15.00",
                    "tax_code": "ZERO",
                    "tax_rate": "0"
                },
                {
                    "description": "On-site calibration",
                    "quantity": "1",
                    "unit": "job",
                    "unit_price": "100.00",
                    "tax_code": "SST",
                    "tax_rate": "8"
                }
            ]
        }),
    )
    .await?;
    let src_id = src_created["id"].as_i64().ok_or(Error::Invalid)?;
    let src_code = src_created["record"]["code"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.transition",
        json!({
            "company_id": COMPANY,
            "id": src_id,
            "revision": 1,
            "status": "sent"
        }),
    )
    .await?;

    // Retire the second product after the source quotation was sent.
    write(
        db,
        plans,
        manager,
        "core.product.update",
        json!({
            "id": retired_prod_id,
            "version": retired_prod_ver,
            "patch": { "status": "retired" }
        }),
    )
    .await?;

    // 4. Duplicate the `sent` quotation via MCP without overrides.
    let today_str: String = checking
        .query_one("SELECT (now() AT TIME ZONE 'UTC')::date::text", &[])
        .await?
        .get(0);
    let dup_plan = plans
        .commit(
            db,
            manager,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.quotation.duplicate".into(),
                input: json!({
                    "company_id": COMPANY,
                    "id": src_id
                }),
            }],
        )
        .await
        .map_err(|error| {
            eprintln!("FAILED: quotation.duplicate commit: {error:?}");
            Error::Invalid
        })?;
    let dup_entry = &dup_plan["results"][0];
    let dup_result = &dup_entry["result"]["result"];
    let dup_id = dup_result["id"].as_i64().ok_or(Error::Invalid)?;
    let dup_number = dup_result["number"].as_str().ok_or(Error::Invalid)?;
    let dup_rec = sales.get(db, manager, COMPANY, "quotation", dup_id).await?;
    let dup_lines = dup_rec.facts["lines"].as_array().ok_or(Error::Invalid)?;
    let dup_history = sales.history(db, manager, COMPANY, dup_id).await?;

    check(
        dup_entry["created"] == json!({"kind": "commerce.sales.quotation", "id_pointer": "/id"})
            && dup_id != src_id
            && !dup_number.is_empty()
            && dup_number == dup_rec.code
            && dup_number != src_code
            && dup_rec.status == "draft"
            && dup_rec.revision == 1,
        "duplicating a sent quotation creates a new draft with fresh id, number, revision 1 and created metadata",
    )?;
    check(
        dup_rec.facts["customer_kind"] == "company"
            && dup_rec.facts["customer_id"].as_i64() == Some(customer_a_id)
            && dup_rec.facts["customer_name"]
                .as_str()
                .is_some_and(|s| !s.is_empty())
            && dup_rec.facts["contact_id"].as_i64() == Some(contact_a_id)
            && dup_rec.facts["currency_code"] == "MYR"
            && dup_rec.facts["price_on"] == today_str
            && dup_rec.facts["valid_until"] == "2999-12-31"
            && dup_rec.facts["reference"] == "DUP-SRC-001"
            && dup_rec.facts["incoterm_code"] == "FOB"
            && dup_rec.facts["payment_term_code"] == "DUPNET30"
            && dup_rec.facts["subtotal"] == "250.00"
            && dup_rec.facts["tax_total"] == "8.00"
            && dup_rec.facts["total"] == "258.00",
        "duplicated quotation preserves customer, contact, currency, terms, reference, totals and defaults price_on to today",
    )?;
    check(
        dup_lines.len() == 3
            && dup_lines[0]["product_id"].as_i64() == Some(active_prod_id)
            && dup_lines[0]["product_code"] == "DUP-ACTIVE"
            && dup_lines[1]["product_id"].is_null()
            && dup_lines[1]["product_code"].is_null()
            && dup_lines[1]["description"] == "Duplicate Soon-Retired Seal"
            && dup_lines[1]["total"] == "30.00"
            && dup_lines[2]["product_id"].is_null()
            && dup_lines[2]["tax_code"] == "SST"
            && dup_lines[2]["tax_rate"] == "8"
            && dup_lines[2]["total"] == "108.00",
        "duplicated lines preserve active product_id, gracefully unlink retired products, and keep typed lines and totals",
    )?;
    check(
        dup_history.len() == 1
            && dup_history[0]["to"] == "draft"
            && dup_history[0]["reason"]
                .as_str()
                .unwrap_or("")
                .contains(&format!("#{src_code}")),
        "duplicated quotation history records initial draft entry referencing source number",
    )?;

    // 5. Duplicate an expired quotation (past valid_until) -> gets a fresh future valid_until.
    let expired_id: i64 = checking
        .query_one(
            "INSERT INTO commerce_sales_documents(tenant_id,company_id,kind,number,status,facts) \
             VALUES($1,$2,'quotation',9202,'expired',$3::jsonb) RETURNING id",
            &[
                &TENANT,
                &COMPANY,
                &json!({
                    "customer_kind": "company",
                    "customer_id": customer_a_id,
                    "customer_code": "company_002",
                    "currency_code": "MYR",
                    "price_on": "2000-01-01",
                    "valid_until": "2000-01-01",
                    "reference": "DUP-EXPIRED",
                    "lines": [{
                        "line_number": 1,
                        "description": "Legacy Service",
                        "quantity": "1",
                        "unit": "lot",
                        "unit_price": "50.00",
                        "tax_code": "ZERO",
                        "tax_rate": "0",
                        "subtotal": "50.00",
                        "tax_total": "0.00",
                        "total": "50.00"
                    }],
                    "subtotal": "50.00",
                    "tax_total": "0.00",
                    "total": "50.00"
                }),
            ],
        )
        .await?
        .get(0);
    let dup_expired = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.duplicate",
        json!({
            "company_id": COMPANY,
            "id": expired_id
        }),
    )
    .await?;
    let dup_exp_valid = dup_expired["record"]["facts"]["valid_until"]
        .as_str()
        .unwrap_or("");
    check(
        dup_expired["record"]["status"] == "draft" && dup_exp_valid > today_str.as_str(),
        "duplicating an expired quotation sets a fresh future valid_until",
    )?;

    // 6. Duplicate with customer override (company B) + reference/valid_until/price_on overrides:
    //    stale contact from customer A is automatically cleared while lines stay intact.
    let dup_override = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.duplicate",
        json!({
            "company_id": COMPANY,
            "id": src_id,
            "customer_kind": "company",
            "customer_id": customer_b_id,
            "reference": "DUP-FOR-B",
            "valid_until": "2999-06-30",
            "price_on": "2026-12-01"
        }),
    )
    .await?;
    let ov_facts = &dup_override["record"]["facts"];
    check(
        ov_facts["customer_kind"] == "company"
            && ov_facts["customer_id"].as_i64() == Some(customer_b_id)
            && ov_facts["customer_code"] == "DUP-CUST-B"
            && ov_facts["contact_id"].is_null()
            && ov_facts["contact_code"].is_null()
            && ov_facts["contact_name"].is_null()
            && ov_facts["reference"] == "DUP-FOR-B"
            && ov_facts["valid_until"] == "2999-06-30"
            && ov_facts["price_on"] == "2026-12-01"
            && ov_facts["lines"].as_array().is_some_and(|l| l.len() == 3)
            && ov_facts["total"] == "258.00",
        "duplicating with a company customer override clears stale contact and applies overrides while keeping lines",
    )?;

    // Also test overriding to a person customer.
    let dup_person = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.duplicate",
        json!({
            "company_id": COMPANY,
            "id": src_id,
            "customer_kind": "person",
            "customer_id": person_customer_id
        }),
    )
    .await?;
    check(
        dup_person["record"]["facts"]["customer_kind"] == "person"
            && dup_person["record"]["facts"]["customer_id"].as_i64() == Some(person_customer_id)
            && dup_person["record"]["facts"]["contact_id"].is_null(),
        "duplicating with a person customer override succeeds and clears company contact",
    )?;

    // 7. Duplicate across operating companies (`target_company_id`).
    let second_company: i64 = checking
        .query_one(
            "SELECT c.id FROM companies c WHERE c.tenant_id=$1 AND c.id<>$2 AND c.deleted_at IS NULL \
             AND NOT EXISTS (SELECT 1 FROM company_relationships r \
             JOIN company_relationship_roles role ON role.tenant_id=r.tenant_id AND role.id=r.role_id \
             WHERE r.tenant_id=c.tenant_id AND r.target_organisation_id=c.id AND r.unlinked_at IS NULL \
             AND role.code IN ('customer','vendor','prospect')) \
             ORDER BY c.id LIMIT 1",
            &[&TENANT, &COMPANY],
        )
        .await?
        .get(0);
    let dup_cross_co = write(
        db,
        plans,
        manager,
        "commerce.sales.quotation.duplicate",
        json!({
            "company_id": COMPANY,
            "id": src_id,
            "target_company_id": second_company
        }),
    )
    .await?;
    let cross_co_id = dup_cross_co["id"].as_i64().ok_or(Error::Invalid)?;
    let cross_co_rec = sales
        .get(db, manager, second_company, "quotation", cross_co_id)
        .await?;
    check(
        cross_co_rec.company_id == second_company
            && cross_co_rec.status == "draft"
            && cross_co_rec.facts["incoterm_code"] == "FOB"
            && cross_co_rec.facts["payment_term_code"].is_null(),
        "duplicating to target_company_id creates draft in destination company, carries standard incoterm and drops company-specific payment term",
    )?;

    // 8. Facade `Sales::duplicate_quotation` inside `MutationBoundary` creates draft cleanly.
    let facade_dup = {
        let client = db.get_mut().await?;
        let mut tx = boundary
            .begin(
                client,
                manager.mutation_context("walkthrough.duplicate_quotation"),
            )
            .await?;
        let rec = sales
            .duplicate_quotation(
                &mut tx,
                manager,
                &json!({
                    "company_id": COMPANY,
                    "id": src_id,
                    "reference": "FACADE-DUP"
                }),
            )
            .await
            .map_err(|_| Error::Invalid)?;
        tx.commit().await?;
        rec
    };
    db.release();
    check(
        facade_dup.status == "draft"
            && facade_dup.revision == 1
            && facade_dup.facts["reference"] == "FACADE-DUP",
        "Sales::duplicate_quotation commits draft cleanly through MutationBoundary",
    )?;

    // 9. UI Duplicate button renders on sent quotation and live `duplicate_quotation` action redirects to new draft.
    let path = HashMap::from([("id".into(), src_id.to_string())]);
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
    check(
        rendered.contains("id=\"commerce-duplicate\"")
            && rendered.contains("data-event=\"duplicate_quotation\"")
            && rendered.contains(">Duplicate<"),
        "sent quotation detail page renders Duplicate button for manager",
    )?;

    let (_html, redirect) = trigger_ui_copy(
        &pages,
        &contracts,
        db,
        manager,
        &credential,
        "quotation",
        "duplicate_quotation",
        src_id,
    )
    .await?;
    let ui_dup_id = redirect
        .as_deref()
        .and_then(|url| url.strip_prefix("/commerce/quotations/"))
        .and_then(|id| id.parse::<i64>().ok())
        .ok_or(Error::Invalid)?;
    let ui_dup_rec = sales
        .get(db, manager, COMPANY, "quotation", ui_dup_id)
        .await?;
    check(
        ui_dup_id != src_id
            && ui_dup_rec.status == "draft"
            && ui_dup_rec.revision == 1
            && ui_dup_rec.facts["reference"] == "DUP-SRC-001"
            && ui_dup_rec.facts["lines"]
                .as_array()
                .is_some_and(|l| l.len() == 3)
            && ui_dup_rec.facts["total"] == "258.00",
        "UI duplicate_quotation action creates draft copy and redirects to /commerce/quotations/<new_id>",
    )?;

    // 10. Security & tenancy refusals.
    // 10a. Outsider lacking `commerce.sales.manage` is refused.
    let unauth = plans
        .preview(
            db,
            &Held(outsider),
            &[PlannedOperation {
                key: "commerce.sales.quotation.duplicate".into(),
                input: json!({
                    "company_id": COMPANY,
                    "id": src_id
                }),
            }],
        )
        .await;
    let unauth_refused = match unauth {
        Err(_) => true,
        Ok(ref val) => val["valid"] == false,
    };
    check(
        unauth_refused,
        "unauthorized caller lacking commerce.sales.manage cannot duplicate a quotation",
    )?;

    // 10b. Cross-tenant source quotation is refused (NotFound).
    let t2_company_id: i64 = checking
        .query_one(
            "SELECT id FROM companies WHERE tenant_id=2 AND deleted_at IS NULL ORDER BY id LIMIT 1",
            &[],
        )
        .await?
        .get(0);
    let t2_quote_id: i64 = checking
        .query_one(
            "INSERT INTO commerce_sales_documents(tenant_id,company_id,kind,number,status,facts) \
             VALUES(2,$1,'quotation',9301,'draft',$2::jsonb) RETURNING id",
            &[
                &t2_company_id,
                &json!({
                    "customer_kind": "company",
                    "customer_id": t2_company_id,
                    "customer_code": "t2-cust",
                    "currency_code": "MYR",
                    "price_on": "2026-01-01",
                    "valid_until": "2999-12-31",
                    "reference": "T2-SECRET",
                    "lines": [],
                    "subtotal": "0.00",
                    "tax_total": "0.00",
                    "total": "0.00"
                }),
            ],
        )
        .await?
        .get(0);
    let cross_tenant_src = plans
        .preview(
            db,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.quotation.duplicate".into(),
                input: json!({
                    "company_id": COMPANY,
                    "id": t2_quote_id
                }),
            }],
        )
        .await;
    let cross_tenant_src_refused = match cross_tenant_src {
        Err(_) => true,
        Ok(ref val) => val["valid"] == false,
    };
    check(
        cross_tenant_src_refused,
        "cross-tenant source quotation ID is refused",
    )?;

    // 10c. Cross-tenant customer override is refused.
    let cross_tenant_cust = plans
        .preview(
            db,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.quotation.duplicate".into(),
                input: json!({
                    "company_id": COMPANY,
                    "id": src_id,
                    "customer_kind": "company",
                    "customer_id": t2_company_id
                }),
            }],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    check(
        cross_tenant_cust["valid"] == false
            && cross_tenant_cust["results"][0]["error"]["fields"]["customer_id"]
                .as_array()
                .is_some_and(|a| !a.is_empty()),
        "cross-tenant customer_id override is refused on customer_id",
    )?;

    // 10d. Quoting own issuing company is refused.
    let self_cust = plans
        .preview(
            db,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.quotation.duplicate".into(),
                input: json!({
                    "company_id": COMPANY,
                    "id": src_id,
                    "customer_kind": "company",
                    "customer_id": COMPANY
                }),
            }],
        )
        .await
        .map_err(|_| Error::Invalid)?;
    check(
        self_cust["valid"] == false
            && self_cust["results"][0]["error"]["fields"]["customer_id"]
                .as_array()
                .is_some_and(|a| !a.is_empty()),
        "overriding customer_id to the issuing company itself is refused",
    )?;

    // 11. Copy sales order to draft quotation (draft, confirmed, cancelled, facade, $ref, UI, search).
    let src_order = write(
        db,
        plans,
        manager,
        "commerce.sales.order.create",
        json!({
            "company_id": COMPANY,
            "customer_kind": "company",
            "customer_code": "DUP-CUST-B",
            "currency_code": "MYR",
            "reference": "ORD-COPY-001",
            "incoterm_code": "FOB",
            "payment_term_code": "DUPNET30",
            "lines": [
                {
                    "product_id": active_prod_id,
                    "description": "Duplicate Active Valve",
                    "quantity": "2",
                    "unit": "pcs",
                    "unit_price": "40.00",
                    "tax_code": "ZERO",
                    "tax_rate": "0"
                },
                {
                    "description": "Commissioning fee",
                    "quantity": "1",
                    "unit": "job",
                    "unit_price": "100.00",
                    "tax_code": "SST",
                    "tax_rate": "8"
                }
            ]
        }),
    )
    .await?;
    let src_order_id = src_order["id"].as_i64().ok_or(Error::Invalid)?;
    let src_order_code = src_order["record"]["code"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    check(
        src_order["record"]["facts"]["customer_name"] == "Duplicate Target Customer B",
        "created sales order records customer_name in facts",
    )?;
    let order_search_hits = sales
        .list(
            db,
            manager,
            &[COMPANY],
            "order",
            "Duplicate Target Customer B",
            "",
            25,
            0,
        )
        .await?;
    check(
        order_search_hits.iter().any(|r| r.id == src_order_id),
        "sales order list search matches stored customer_name",
    )?;

    // 11a. Copy draft sales order via MCP -> draft quotation with lines, tax, terms, history.
    let copy_plan = plans
        .commit(
            db,
            manager,
            &Held(manager),
            &[PlannedOperation {
                key: "commerce.sales.order.copy_to_quotation".into(),
                input: json!({
                    "company_id": COMPANY,
                    "id": src_order_id
                }),
            }],
        )
        .await
        .map_err(|error| {
            eprintln!("FAILED: order.copy_to_quotation commit: {error:?}");
            Error::Invalid
        })?;
    let copy_entry = &copy_plan["results"][0];
    let copy_result = &copy_entry["result"]["result"];
    let copy_quote_id = copy_result["id"].as_i64().ok_or(Error::Invalid)?;
    let copy_quote = sales
        .get(db, manager, COMPANY, "quotation", copy_quote_id)
        .await?;
    let copy_lines = copy_quote.facts["lines"].as_array().ok_or(Error::Invalid)?;
    let copy_history = sales.history(db, manager, COMPANY, copy_quote_id).await?;
    check(
        copy_entry["created"] == json!({"kind": "commerce.sales.quotation", "id_pointer": "/id"})
            && copy_quote.kind == "quotation"
            && copy_quote.status == "draft"
            && copy_quote.revision == 1
            && copy_quote.facts["customer_kind"] == "company"
            && copy_quote.facts["customer_id"].as_i64() == Some(customer_b_id)
            && copy_quote.facts["customer_code"] == "DUP-CUST-B"
            && copy_quote.facts["customer_name"] == "Duplicate Target Customer B"
            && copy_quote.facts["currency_code"] == "MYR"
            && copy_quote.facts["price_on"] == today_str
            && copy_quote.facts["valid_until"]
                .as_str()
                .is_some_and(|d| d > today_str.as_str())
            && copy_quote.facts["reference"] == "ORD-COPY-001"
            && copy_quote.facts["incoterm_code"] == "FOB"
            && copy_quote.facts["payment_term_code"] == "DUPNET30"
            && copy_quote.facts["subtotal"] == "180.00"
            && copy_quote.facts["tax_total"] == "8.00"
            && copy_quote.facts["total"] == "188.00"
            && copy_lines.len() == 2
            && copy_lines[0]["product_id"].as_i64() == Some(active_prod_id)
            && copy_lines[1]["tax_code"] == "SST"
            && copy_lines[1]["tax_rate"] == "8",
        "copying a draft sales order creates a draft quotation preserving customer, terms, lines, tax and totals",
    )?;
    check(
        copy_history.len() == 1
            && copy_history[0]["to"] == "draft"
            && copy_history[0]["reason"] == format!("Copied from sales order #{src_order_code}"),
        "copied quotation history records source sales order number",
    )?;
    let quote_search_hits = sales
        .list(
            db,
            manager,
            &[COMPANY],
            "quotation",
            "Duplicate Target Customer B",
            "",
            25,
            0,
        )
        .await?;
    check(
        quote_search_hits.iter().any(|r| r.id == copy_quote_id),
        "quotation list search matches stored customer_name",
    )?;

    // 11b. Confirm order, then copy confirmed order via `Sales::copy_order_to_quotation` facade.
    write(
        db,
        plans,
        manager,
        "commerce.sales.order.transition",
        json!({
            "company_id": COMPANY,
            "id": src_order_id,
            "revision": 1,
            "status": "confirmed"
        }),
    )
    .await?;
    let facade_ord_copy = {
        let client = db.get_mut().await?;
        let mut tx = boundary
            .begin(
                client,
                manager.mutation_context("walkthrough.copy_order_to_quotation"),
            )
            .await?;
        let rec = sales
            .copy_order_to_quotation(
                &mut tx,
                manager,
                &json!({
                    "company_id": COMPANY,
                    "id": src_order_id,
                    "reference": "FACADE-ORD-COPY"
                }),
            )
            .await
            .map_err(|_| Error::Invalid)?;
        tx.commit().await?;
        rec
    };
    db.release();
    check(
        facade_ord_copy.kind == "quotation"
            && facade_ord_copy.status == "draft"
            && facade_ord_copy.revision == 1
            && facade_ord_copy.facts["reference"] == "FACADE-ORD-COPY"
            && facade_ord_copy.facts["total"] == "188.00",
        "Sales::copy_order_to_quotation copies confirmed order into draft quotation via MutationBoundary",
    )?;

    // 11c. Cancel order, then copy cancelled order via MCP.
    write(
        db,
        plans,
        manager,
        "commerce.sales.order.transition",
        json!({
            "company_id": COMPANY,
            "id": src_order_id,
            "revision": 2,
            "status": "cancelled",
            "reason": "Re-quoting revised scope"
        }),
    )
    .await?;
    let cancelled_copy = write(
        db,
        plans,
        manager,
        "commerce.sales.order.copy_to_quotation",
        json!({
            "company_id": COMPANY,
            "id": src_order_id
        }),
    )
    .await?;
    check(
        cancelled_copy["record"]["kind"] == "quotation"
            && cancelled_copy["record"]["status"] == "draft"
            && cancelled_copy["record"]["facts"]["total"] == "188.00",
        "copying a cancelled sales order creates a draft quotation",
    )?;

    // 11d. Single-plan `$ref` chaining: order.create -> order.copy_to_quotation.
    let ref_plan = plans
        .commit(
            db,
            manager,
            &Held(manager),
            &[
                PlannedOperation {
                    key: "commerce.sales.order.create".into(),
                    input: json!({
                        "company_id": COMPANY,
                        "customer_kind": "company",
                        "customer_code": "DUP-CUST-B",
                        "currency_code": "MYR",
                        "reference": "ORD-REF-CHAIN",
                        "lines": [{
                            "description": "Chained order item",
                            "quantity": "1",
                            "unit": "pcs",
                            "unit_price": "75.00",
                            "tax_code": "ZERO",
                            "tax_rate": "0"
                        }]
                    }),
                },
                PlannedOperation {
                    key: "commerce.sales.order.copy_to_quotation".into(),
                    input: json!({
                        "company_id": COMPANY,
                        "id": {"$ref": "1.id"}
                    }),
                },
            ],
        )
        .await
        .map_err(|error| {
            eprintln!("FAILED: $ref order.copy_to_quotation chain: {error:?}");
            Error::Invalid
        })?;
    let chained_quote_id = ref_plan["results"][1]["result"]["result"]["id"]
        .as_i64()
        .ok_or(Error::Invalid)?;
    let chained_quote = sales
        .get(db, manager, COMPANY, "quotation", chained_quote_id)
        .await?;
    check(
        chained_quote.status == "draft"
            && chained_quote.facts["reference"] == "ORD-REF-CHAIN"
            && chained_quote.facts["total"] == "75.00",
        "single-plan $ref chaining from order.create to order.copy_to_quotation commits cleanly",
    )?;

    // 11e. UI "Copy to quotation" button renders on sales order detail page and redirects to /commerce/quotations/{id}.
    let order_path = HashMap::from([("id".into(), src_order_id.to_string())]);
    let order_rendered = pages
        .0
        .render(PageRequest {
            db,
            operation: "order",
            scope: Some(manager),
            path: &order_path,
            query: &query,
            body: &[],
            framed: false,
        })
        .await?
        .html;
    check(
        order_rendered.contains("id=\"commerce-copy-to-quotation\"")
            && order_rendered.contains("data-event=\"copy_order_to_quotation\"")
            && order_rendered.contains(">Copy to quotation<"),
        "sales order detail page renders Copy to quotation button for manager",
    )?;

    let (_ord_html, ord_redirect) = trigger_ui_copy(
        &pages,
        &contracts,
        db,
        manager,
        &credential,
        "order",
        "copy_order_to_quotation",
        src_order_id,
    )
    .await?;
    let ui_ord_quote_id = ord_redirect
        .as_deref()
        .and_then(|url| url.strip_prefix("/commerce/quotations/"))
        .and_then(|id| id.parse::<i64>().ok())
        .ok_or(Error::Invalid)?;
    let ui_ord_quote = sales
        .get(db, manager, COMPANY, "quotation", ui_ord_quote_id)
        .await?;
    check(
        ui_ord_quote.kind == "quotation"
            && ui_ord_quote.status == "draft"
            && ui_ord_quote.revision == 1
            && ui_ord_quote.facts["reference"] == "ORD-COPY-001"
            && ui_ord_quote.facts["total"] == "188.00",
        "UI copy_order_to_quotation action creates draft quotation and redirects to /commerce/quotations/<new_id>",
    )?;

    // 11f. Outsider lacking `commerce.sales.manage` is refused for order.copy_to_quotation.
    let unauth_ord = plans
        .preview(
            db,
            &Held(outsider),
            &[PlannedOperation {
                key: "commerce.sales.order.copy_to_quotation".into(),
                input: json!({
                    "company_id": COMPANY,
                    "id": src_order_id
                }),
            }],
        )
        .await;
    let unauth_ord_refused = match unauth_ord {
        Err(_) => true,
        Ok(ref val) => val["valid"] == false,
    };
    check(
        unauth_ord_refused,
        "unauthorized caller lacking commerce.sales.manage cannot copy an order to a quotation",
    )?;

    Ok(())
}
