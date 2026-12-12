//! A consumer calls the documented order port in its own audited transaction.
use crate::{check, write, COMPANY, TENANT};
use bilibi_agent_api::plans::Plans;
use bilibi_database::{Db, Error, MutationBoundary, Result};
use bilibi_module_registry::Services;
use bilibi_ports::{PortError, Ports};
use bilibi_tenancy::Scope;
use bilibi_walkthrough_fixture::Checking;
use serde_json::{json, Value};

const PORT: &str = "commerce/sales.order_create";
const DATE: &str = "2035-05-19";
const ACTION: &str = "walkthrough.duplicate_order";

fn unexpected(error: PortError) -> Error {
    eprintln!("Unexpected order port error: {error:?}");
    Error::Invalid
}

pub(crate) async fn run(
    db: &mut Db,
    services: &Services,
    checking: &Checking,
    plans: &Plans,
    manager: &Scope,
    outsider: &Scope,
) -> Result<()> {
    let ports = services.get::<Ports>(bilibi_ports::SERVICE)?;
    let boundary = services.get::<MutationBoundary>("base/database.mutations")?;
    check(
        ports.writable(PORT),
        "the sales order write port is mounted",
    )?;
    let customer: i64 = checking
        .query_one(
            "SELECT id FROM companies WHERE tenant_id=$1 AND code='company_002'",
            &[&TENANT],
        )
        .await?
        .get(0);
    let product = write(
        db,
        plans,
        manager,
        "core.product.create",
        json!({"name":"Test bracket","kind":"goods","base_unit":"piece"}),
    )
    .await?;
    let product = product["id"].as_i64().ok_or(Error::Invalid)?;
    let input = json!({
        "company_id": COMPANY,
        "customer_kind": "company",
        "customer_id": customer,
        "currency_code": "MYR",
        "delivery_date": DATE,
        "lines": [
            {"description":"Test fitting","unit":"piece","quantity":"1","unit_price":"2","tax_code":"ZERO","tax_rate":"0"},
            {"product_id":product,"quantity":"2","tax_code":"ZERO","tax_rate":"0"}
        ]
    });
    let count = async || -> Result<i64> {
        Ok(checking
            .query_one(
                "SELECT count(*) FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='order'",
                &[&TENANT, &COMPANY],
            )
            .await?
            .get(0))
    };
    let before = count().await?;

    let mut unusable = input.clone();
    unusable["customer_id"] = json!(i64::MAX);
    unusable["delivery_date"] = json!("2035-02-30");
    for request in [&input, &unusable] {
        let mut tx = boundary
            .begin(db.get_mut().await?, outsider.mutation_context(ACTION))
            .await?;
        let refusal = ports
            .write::<_, Value>(&mut tx, outsider, PORT, request)
            .await;
        check(
            matches!(refusal, Err(PortError::Refused(Error::Forbidden))),
            "the order write port requires Commerce work access at the selling company",
        )?;
        check(
            tx.commit().await.is_err(),
            "an access refusal ends the caller's write",
        )?;
    }

    let mut tx = boundary
        .begin(db.get_mut().await?, manager.mutation_context(ACTION))
        .await?;
    let answer: Value = ports
        .write(&mut tx, manager, PORT, &input)
        .await
        .map_err(unexpected)?;
    check(
        answer["refused"][0]["field"] == "lines" && answer.get("order_id").is_none(),
        "the second line is refused when it has no price for the selling company",
    )?;
    let mut invalid_date = input.clone();
    invalid_date["delivery_date"] = json!("2035-02-30");
    let answer: Value = ports
        .write(&mut tx, manager, PORT, &invalid_date)
        .await
        .map_err(unexpected)?;
    check(
        answer["refused"][0]["field"] == "delivery_date" && answer.get("order_id").is_none(),
        "an invalid delivery date is refused",
    )?;
    for unusable in [i64::MAX, COMPANY] {
        let mut request = input.clone();
        request["customer_id"] = json!(unusable);
        let answer: Value = ports
            .write(&mut tx, manager, PORT, &request)
            .await
            .map_err(unexpected)?;
        check(
            answer["refused"][0]["field"] == "customer_id" && answer.get("order_id").is_none(),
            "a missing or nonselectable customer is refused on customer_id",
        )?;
    }
    tx.commit().await?;
    check(count().await? == before, "refused requests wrote no order")?;
    db.release();

    write(db, plans, manager, "core.product.price.add", json!({
        "product":product,"company_id":COMPANY,"currency":"MYR","effective_on":"2000-01-01","amount":"12.50"
    })).await?;
    let mut tx = boundary
        .begin(db.get_mut().await?, manager.mutation_context(ACTION))
        .await?;
    let answer: Value = ports
        .write(&mut tx, manager, PORT, &input)
        .await
        .map_err(unexpected)?;
    let rolled_back = answer["order_id"].as_i64().ok_or(Error::Invalid)?;
    check(
        tx.sql()
            .query_one(
                "SELECT status FROM commerce_sales_documents WHERE tenant_id=$1 AND id=$2",
                &[&TENANT, &rolled_back],
            )
            .await?
            .get::<_, String>(0)
            == "draft",
        "the caller can use the new draft within its own transaction",
    )?;
    check(
        count().await? == before,
        "other transactions cannot see the draft yet",
    )?;
    let failure = tx.sql().batch_execute("SELECT 1 / 0").await;
    check(failure.is_err(), "a later caller statement failed")?;
    tx.rollback().await?;
    check(
        count().await? == before,
        "the later failure rolled back the entire draft order",
    )?;

    let mut tx = boundary
        .begin(db.get_mut().await?, manager.mutation_context(ACTION))
        .await?;
    let answer: Value = ports
        .write(&mut tx, manager, PORT, &input)
        .await
        .map_err(unexpected)?;
    let id = answer["order_id"].as_i64().ok_or(Error::Invalid)?;
    tx.commit().await?;
    db.release();
    let row = checking.query_one(
        "SELECT status, facts, shipping FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind='order'",
        &[&TENANT, &COMPANY, &id],
    ).await?;
    let facts: Value = row.get(1);
    let shipping: Value = row.get(2);
    check(
        count().await? == before + 1
            && row.get::<_, String>(0) == "draft"
            && facts["customer_id"] == customer
            && facts["lines"].as_array().is_some_and(|lines| lines.len() == 2)
            && facts["lines"][1]["product_id"] == product
            && facts["total"] == "27.00"
            && shipping["eta"] == DATE,
        "the commit saves one draft with the requested customer and delivery date and both priced lines",
    )?;
    let audit = checking.query_one(
        "SELECT count(*) FROM base_audit_mutations WHERE tenant_id=$1 AND auditable_type='commerce.sales.order' AND auditable_id=$2 AND actor_type='user' AND actor_id=$3",
        &[&TENANT, &id.to_string(), &manager.user()],
    ).await?;
    check(
        audit.get::<_, i64>(0) == 1,
        "the committed order is audited once as the caller",
    )?;
    Ok(())
}
