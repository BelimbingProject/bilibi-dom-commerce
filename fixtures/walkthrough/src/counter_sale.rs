//! A counter sale posts an order and its delivered delivery in one step.
use crate::{check, write, COMPANY, TENANT};
use bilibi_agent_api::plans::{PlannedOperation, Plans};
use bilibi_database::{Db, Result};
use bilibi_tenancy::Scope;
use bilibi_walkthrough_fixture::Checking;
use serde_json::json;

pub(crate) async fn run(
    db: &mut Db,
    plans: &Plans,
    checking: &Checking,
    manager: &Scope,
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
    Ok(())
}
