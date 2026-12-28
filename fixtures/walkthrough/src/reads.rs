//! Read operations and the sales pages agree on which companies are visible.
use crate::{check, write, COMPANY, TENANT};
use bilibi_agent_api::{plans::Plans, Error as AgentError, Registry};
use bilibi_commerce_sales::Sales;
use bilibi_database::{Db, Error, Result};
use bilibi_module_registry::Services;
use bilibi_tenancy::{Authentication, Scope};
use bilibi_ui::page::{PageRequest, PageService};
use serde_json::{json, Value};
use std::collections::HashMap;

fn text_cells(html: &str) -> Vec<&str> {
    html.split_once("item-sales")
        .map_or("", |(_, rest)| rest)
        .split('>')
        .skip(1)
        .filter_map(|part| part.split('<').next())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .collect()
}

const OTHER_TENANT: i64 = 2;
const OTHER_COMPANY: i64 = 100;
const MARKER: &str = "read-proof-other-tenant";

fn outcome(result: &std::result::Result<Value, AgentError>) -> &'static str {
    match result {
        Ok(_) => "ok",
        Err(AgentError::Forbidden | AgentError::Backend(Error::Forbidden)) => "forbidden",
        Err(AgentError::NotFound | AgentError::Backend(Error::NotFound)) => "not_found",
        Err(other) => {
            println!("FAILED: read answered {other:?}");
            "other"
        }
    }
}

pub(crate) async fn run(
    db: &mut Db,
    services: &Services,
    registry: &Registry,
    plans: &Plans,
    sales: &Sales,
    checking: &bilibi_walkthrough_fixture::Checking,
    auth: &Authentication,
    manager: &Scope,
    outsider: &Scope,
) -> Result<()> {
    let key = "commerce.sales.by_item";
    for monthly in [false, true] {
        let response = registry
            .read(
                db,
                manager,
                key,
                &json!({"company_id":COMPANY,"monthly":monthly}),
            )
            .await
            .map_err(|error| {
                eprintln!("{key} failed: {error:?}");
                Error::Invalid
            })?;
        let result = &response["result"];
        let items = result["items"].as_array().ok_or(Error::Invalid)?;
        check(
            result["dates"]
                .as_array()
                .is_some_and(|dates| dates.len() == if monthly { 12 } else { 7 })
                && items.iter().any(|item| {
                    item["description"] == "Counter cup"
                        && item["sales"] == "11.81"
                        && item["quantity"] == "1"
                })
                && items.iter().any(|item| {
                    item["description"] == "Almond danish"
                        && item["sales"] == "0.00"
                        && item["quantity"] == "0"
                })
                && items.iter().any(|item| {
                    item["description"] == "Butter croissant"
                        && item["sales"] == "0.00"
                        && item["quantity"] == "0"
                }),
            "sales by item excludes shelf tax and nets received returns and counter undo exactly once",
        )?;
    }
    let pages = services.get::<PageService<Scope, Error>>("commerce/sales.pages")?;
    let items_query = |measure: &str| {
        HashMap::from([
            ("tab".into(), "items".into()),
            ("company".into(), COMPANY.to_string()),
            ("measure".into(), measure.into()),
        ])
    };
    let sales_html = pages
        .0
        .render(PageRequest {
            db,
            operation: "orders",
            scope: Some(manager),
            path: &HashMap::new(),
            query: &items_query("sales"),
            body: &[],
            framed: false,
        })
        .await?
        .html;
    let sales_cells = text_cells(&sales_html);
    check(
        sales_cells.contains(&"Counter cup")
            && sales_cells.contains(&"11.81")
            && sales_cells.iter().filter(|&&cell| cell == "0.00").count() >= 6
            && !sales_cells.contains(&"0"),
        "sales by item page formats empty net sales cells with the currency's decimals",
    )?;
    let qty_html = pages
        .0
        .render(PageRequest {
            db,
            operation: "orders",
            scope: Some(manager),
            path: &HashMap::new(),
            query: &items_query("quantity"),
            body: &[],
            framed: false,
        })
        .await?
        .html;
    let qty_cells = text_cells(&qty_html);
    check(
        qty_cells.contains(&"Counter cup")
            && qty_cells.contains(&"1")
            && qty_cells.iter().filter(|&&cell| cell == "0").count() >= 6,
        "sales by item quantity page shows integer zero for inactive days",
    )?;
    for (reader, company) in [(outsider, COMPANY), (manager, OTHER_COMPANY)] {
        let denied = registry
            .read(db, reader, key, &json!({"company_id":company}))
            .await;
        check(
            matches!(outcome(&denied), "forbidden" | "not_found"),
            "sales by item requires both sales access and a work company",
        )?;
    }
    let customer: i64 = checking
        .query_one(
            "SELECT id FROM companies WHERE tenant_id=$1 AND code='company_002'",
            &[&TENANT],
        )
        .await?
        .get(0);
    let contact: Option<i64> = checking
        .query_opt(
            "SELECT person_id FROM person_affiliations WHERE tenant_id=$1 AND organisation_id=$2 AND unlinked_at IS NULL ORDER BY person_id LIMIT 1",
            &[&TENANT, &customer],
        )
        .await?
        .map(|row| row.get(0));
    let mut input = json!({
        "company_id": COMPANY,
        "customer_kind": "company",
        "customer_code": "company_002",
        "currency_code": "MYR",
        "valid_until": "2999-12-31",
        "reference": "READ-PROOF",
        "lines": [{
            "description": "Readable Widget",
            "quantity": "2",
            "unit": "pcs",
            "unit_price": "10.00",
            "tax_code": "SST",
            "tax_rate": "8"
        }]
    });
    if let Some(contact_id) = contact {
        input["contact_id"] = json!(contact_id);
    }
    let created = write(db, plans, manager, "commerce.sales.quotation.create", input).await?;
    let id = created["id"].as_i64().ok_or(Error::Invalid)?;
    let number = created["number"].as_str().ok_or(Error::Invalid)?.to_owned();
    let code = created["record"]["code"]
        .as_str()
        .ok_or(Error::Invalid)?
        .to_owned();
    check(
        number == code && created["record"]["number"].as_str() == Some(code.as_str()),
        "quotation create returns matching top-level number and record number/code",
    )?;
    let page = sales.get(db, manager, COMPANY, "quotation", id).await?;

    let got = registry
        .read(
            db,
            manager,
            "commerce.sales.quotation.get",
            &json!({"company_id": COMPANY, "id": id}),
        )
        .await
        .map_err(|error| {
            println!("FAILED: quotation get for the page's company: {error:?}");
            Error::Invalid
        })?;
    let record = &got["result"];
    check(
        record["id"].as_i64() == Some(page.id)
            && record["number"].as_str() == Some(page.code.as_str())
            && record["revision"].as_i64() == Some(page.revision)
            && record["status"].as_str() == Some(page.status.as_str())
            && record["code"].as_str() == Some(page.code.as_str())
            && record["company_id"].as_i64() == Some(COMPANY)
            && record["facts"] == page.facts
            && record["url"].as_str() == Some(&format!("/commerce/quotations/{id}")),
        "quotation get matches the page record, including number, lines, totals and contact",
    )?;
    check(
        record["facts"]["lines"][0]["description"] == "Readable Widget"
            && record["facts"]["subtotal"].as_str().is_some()
            && record["facts"]["tax_total"].as_str().is_some()
            && record["facts"]["total"] == page.facts["total"]
            && record["facts"].get("contact_id").is_some()
            && record["history"].is_array(),
        "the read includes lines, the document total, contact and history",
    )?;
    if let Some(contact_id) = contact {
        check(
            record["facts"]["contact_id"].as_i64() == Some(contact_id)
                && record["facts"]["contact_name"]
                    .as_str()
                    .is_some_and(|name| !name.is_empty()),
            "the saved contact is the one the page stored",
        )?;
    }

    let listed = registry
        .read(
            db,
            manager,
            "commerce.sales.quotation.list",
            &json!({"company_id": COMPANY, "search": code, "page_size": 100}),
        )
        .await
        .map_err(|error| {
            println!("FAILED: quotation list: {error:?}");
            Error::Invalid
        })?;
    let page_rows = sales
        .list(db, manager, &[COMPANY], "quotation", &code, "", 100, 0)
        .await?;
    let agent_ids: Vec<i64> = listed["result"]["items"]
        .as_array()
        .ok_or(Error::Invalid)?
        .iter()
        .filter_map(|row| row["id"].as_i64())
        .collect();
    let page_ids: Vec<i64> = page_rows.iter().map(|row| row.id).collect();
    check(
        agent_ids == page_ids && agent_ids.contains(&id),
        "quotation list returns the same rows as the page for that company",
    )?;

    // An operating company with no desk for this person. The quotation proof
    // already points a customer relationship at one company, so skip current
    // trading partners. A second desk must open the same rows to the page and agent.
    let second: i64 = checking
        .query_one(
            "SELECT c.id FROM companies c WHERE c.tenant_id=$1 AND c.id<>$2 AND c.deleted_at IS NULL AND c.status='active' \
             AND NOT EXISTS (SELECT 1 FROM company_relationships r \
             JOIN company_relationship_roles role ON role.tenant_id=r.tenant_id AND role.id=r.role_id \
             WHERE r.tenant_id=c.tenant_id AND r.target_organisation_id=c.id AND r.unlinked_at IS NULL \
             AND (r.effective_from IS NULL OR r.effective_from<=base_company_today(r.tenant_id,NULL)) \
             AND (r.effective_to IS NULL OR r.effective_to>=base_company_today(r.tenant_id,NULL)) \
             AND role.code IN ('customer','vendor','prospect')) \
             ORDER BY c.id LIMIT 1",
            &[&TENANT, &COMPANY],
        )
        .await?
        .get(0);
    let second_id: i64 = checking
        .query_one(
            "INSERT INTO commerce_sales_documents(tenant_id,company_id,kind,number,status,facts) VALUES($1,$2,'quotation',9001,'draft',$3::jsonb) RETURNING id",
            &[&TENANT, &second, &json!({"reference":"read-proof-other-company","customer_code":"readproofco","lines":[],"subtotal":"0.00","tax_total":"0.00","total":"0.00","contact_id":null})],
        )
        .await?
        .get(0);
    let partner: i64 = checking
        .query_one(
            "SELECT id FROM companies WHERE tenant_id=$1 AND id<>$2 AND id<>$3 AND deleted_at IS NULL ORDER BY id DESC LIMIT 1",
            &[&TENANT, &COMPANY, &second],
        )
        .await?
        .get(0);
    checking
        .execute(
            "INSERT INTO company_relationships(tenant_id,source_organisation_id,target_organisation_id,role_id) SELECT $1,$2,$3,id FROM company_relationship_roles WHERE tenant_id=$1 AND code='customer'",
            &[&TENANT, &COMPANY, &partner],
        )
        .await?;
    let before = registry
        .read(
            db,
            manager,
            "commerce.sales.quotation.list",
            &json!({"company_id":second,"page_size":100}),
        )
        .await;
    check(
        !sales.page_companies(db, manager).await?.contains(&second)
            && matches!(
                sales.get(db, manager, second, "quotation", second_id).await,
                Err(Error::Forbidden)
            )
            && outcome(&before) == "forbidden",
        "a sales grant alone cannot disclose quotations from a company without a desk",
    )?;
    let users = services.get::<bilibi_user::UserService>("core/user.accounts")?;
    let client = db.get().await?;
    let operator = auth
        .authenticate(&**client, TENANT, crate::CORE_ADMIN, "walkthrough".into())
        .await?;
    db.release();
    users
        .set_desk(db, &operator, second, manager.user(), true)
        .await?;
    let page_companies = sales.page_companies(db, manager).await?;
    check(
        page_companies.contains(&COMPANY)
            && page_companies.contains(&second)
            && !page_companies.contains(&partner),
        "the sales pages list both operating companies and leave out the trading partner",
    )?;
    let page_second = sales
        .list(
            db,
            manager,
            &[second],
            "quotation",
            "readproofco",
            "",
            100,
            0,
        )
        .await?;
    let other_company = registry
        .read(
            db,
            manager,
            "commerce.sales.quotation.list",
            &json!({"company_id": second, "search": "readproofco", "page_size": 100}),
        )
        .await
        .map_err(|error| {
            println!("FAILED: list of the other operating company: {error:?}");
            Error::Invalid
        })?;
    let agent_second: Vec<i64> = other_company["result"]["items"]
        .as_array()
        .ok_or(Error::Invalid)?
        .iter()
        .filter_map(|row| row["id"].as_i64())
        .collect();
    let page_second_ids: Vec<i64> = page_second.iter().map(|row| row.id).collect();
    check(
        agent_second == page_second_ids && agent_second.contains(&second_id),
        "the second desk opens the same quotation through the page and the agent",
    )?;
    let partner_page = sales
        .list(db, manager, &[partner], "quotation", "", "", 100, 0)
        .await;
    let partner_detail = format!("{partner_page:?}");
    let partner_refused = matches!(partner_page, Err(Error::Forbidden));
    if !partner_refused {
        println!("FAILED: page list of a trading partner: {partner_detail}");
    }
    check(
        partner_refused,
        "the page does not list documents for a trading partner",
    )?;
    let partner_read = registry
        .read(
            db,
            manager,
            "commerce.sales.quotation.list",
            &json!({"company_id": partner, "page_size": 100}),
        )
        .await;
    check(
        outcome(&partner_read) == "forbidden",
        "a read of a trading partner is refused",
    )?;
    let own_rows = sales
        .list(db, manager, &[COMPANY], "quotation", "", "", 100, 0)
        .await?;
    check(
        own_rows.iter().all(|row| row.id != second_id),
        "this company's page list has none of the other company's rows",
    )?;
    let crossed = registry
        .read(
            db,
            manager,
            "commerce.sales.quotation.get",
            &json!({"company_id": COMPANY, "id": second_id}),
        )
        .await;
    check(
        outcome(&crossed) == "not_found",
        "a document of another company is not found when read under this company",
    )?;

    checking
        .execute(
            "INSERT INTO commerce_sales_documents(tenant_id,company_id,kind,number,status,facts) VALUES($1,$2,'quotation',1,'draft',$3::jsonb)",
            &[
                &OTHER_TENANT,
                &OTHER_COMPANY,
                &json!({
                    "reference": MARKER,
                    "customer_code": "hidden",
                    "lines": [{"description": "Hidden"}],
                    "total": "1.00",
                    "contact_id": null
                }),
            ],
        )
        .await?;
    let foreign = registry
        .read(
            db,
            manager,
            "commerce.sales.quotation.list",
            &json!({"company_id": OTHER_COMPANY, "search": MARKER, "page_size": 100}),
        )
        .await;
    check(
        outcome(&foreign) == "not_found",
        "another tenant's company is not found",
    )?;
    let foreign_get = registry
        .read(
            db,
            manager,
            "commerce.sales.quotation.get",
            &json!({"company_id": OTHER_COMPANY, "id": 1}),
        )
        .await;
    check(
        outcome(&foreign_get) == "not_found",
        "another tenant's quotation is not found",
    )?;
    let own_list = registry
        .read(
            db,
            manager,
            "commerce.sales.quotation.list",
            &json!({"company_id": COMPANY, "page_size": 100}),
        )
        .await
        .map_err(|_| Error::Invalid)?;
    let leaked = own_list["result"]["items"].as_array().is_some_and(|items| {
        items.iter().any(|row| {
            row["facts"]["reference"].as_str() == Some(MARKER)
                || row["company_id"].as_i64() == Some(OTHER_COMPANY)
        })
    });
    check(
        !leaked,
        "this tenant's list has none of the other tenant's rows",
    )?;

    let missing_view = registry
        .read(
            db,
            outsider,
            "commerce.sales.quotation.list",
            &json!({"company_id": COMPANY, "page_size": 100}),
        )
        .await;
    check(
        outcome(&missing_view) == "forbidden",
        "a person without commerce.sales.view is refused",
    )?;
    let missing_get = registry
        .read(
            db,
            outsider,
            "commerce.sales.quotation.get",
            &json!({"company_id": COMPANY, "id": id}),
        )
        .await;
    check(
        outcome(&missing_get) == "forbidden",
        "reading one quotation without commerce.sales.view is refused",
    )?;

    let other_scope = {
        let client = db.get().await?;
        auth.authenticate(&**client, OTHER_TENANT, 5, "walkthrough".into())
            .await?
    };
    db.release();
    let other_person = registry
        .read(
            db,
            &other_scope,
            "commerce.sales.quotation.get",
            &json!({"company_id": COMPANY, "id": id}),
        )
        .await;
    check(
        matches!(outcome(&other_person), "forbidden" | "not_found"),
        "the other tenant's person cannot read this tenant's quotation",
    )?;

    for key in [
        "commerce.sales.order.list",
        "commerce.sales.delivery.list",
        "commerce.sales.return.list",
    ] {
        let page = registry
            .read(
                db,
                manager,
                key,
                &json!({"company_id": COMPANY, "page_size": 1}),
            )
            .await
            .map_err(|error| {
                println!("FAILED: {key} for the page company: {error:?}");
                Error::Invalid
            })?;
        check(
            page["result"]["items"].is_array() && page["result"]["page"].as_i64() == Some(1),
            &format!("{key} lists only the caller's company"),
        )?;
        let denied = registry
            .read(
                db,
                outsider,
                key,
                &json!({"company_id": COMPANY, "page_size": 1}),
            )
            .await;
        check(
            outcome(&denied) == "forbidden",
            &format!("{key} refuses a person without commerce.sales.view"),
        )?;
        let foreign_kind = registry
            .read(
                db,
                manager,
                key,
                &json!({"company_id": OTHER_COMPANY, "page_size": 1}),
            )
            .await;
        check(
            outcome(&foreign_kind) == "not_found",
            &format!("{key} does not open another tenant's company"),
        )?;
    }
    Ok(())
}
