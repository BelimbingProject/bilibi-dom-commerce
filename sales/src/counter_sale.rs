//! Counter sale: one day's sales by item, posted in one go.
//!
//! A counter sale is not a second ledger. It drives the existing document
//! path inside one transaction: create and confirm a sales order, then create
//! and deliver its delivery order. Stock issue (Factory) and the customer
//! invoice (Finance) follow from the events those documents already record.
use crate::{
    operations::{commit_write, preview_write, schema},
    prepare, records, CONFIRM, MANAGE, MODULE,
};
use bilibi_agent_api::{
    Channels, CreatedRecord, Handler, Operation, OperationClient, OperationFuture, WriteHandler,
};
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

const ORDER_POSTED: &str = "order.create";
const ORDER_CONFIRMED: &str = "order.transition";
const DELIVERY_CREATED: &str = "delivery.create";
const DELIVERY_DELIVERED: &str = "delivery.transition";

fn counter_schema() -> Value {
    let mut schema = schema(ORDER_POSTED);
    if let Some(properties) = schema["properties"].as_object_mut() {
        // A counter sale always starts a new order; it cannot copy a quotation.
        properties.remove("quotation_id");
        properties.remove("quotation_number");
    }
    schema["required"] = json!([
        "company_id",
        "customer_kind",
        "customer_code",
        "currency_code",
        "lines"
    ]);
    schema
}

fn output() -> Value {
    json!({
        "type": "object",
        "required": ["id", "number", "order", "delivery"],
        "properties": {
            "id": {"type": "integer", "description": "The confirmed sales order ID."},
            "number": {"type": "string", "description": "The sales order number."},
            "order": {"type": "object", "description": "The confirmed sales order."},
            "delivery": {
                "type": "object",
                "required": ["id", "number", "record"],
                "properties": {
                    "id": {"type": "integer", "description": "The delivered delivery order ID."},
                    "number": {"type": "string", "description": "The delivery order number."},
                    "record": {"type": "object", "description": "The delivered delivery order."}
                }
            }
        }
    })
}

fn id_of(v: &Value) -> bilibi_agent_api::Result<i64> {
    v.get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| bilibi_database::Error::Internal.into())
}

fn revision_of(v: &Value) -> bilibi_agent_api::Result<i64> {
    v.get("record")
        .and_then(|r| r.get("revision"))
        .and_then(Value::as_i64)
        .ok_or_else(|| bilibi_database::Error::Internal.into())
}

/// The input with its reference: the one given, else the day it is priced on.
async fn with_reference(
    c: &dyn bilibi_tenancy::ProofClient,
    s: &Scope,
    company: i64,
    v: &Value,
) -> bilibi_database::Result<Value> {
    let mut input = v.clone();
    if prepare::text(v, "reference").is_empty() {
        let day = match prepare::text(v, "price_on") {
            "" => prepare::today(c, s, company).await?,
            day => day.to_owned(),
        };
        input["reference"] = json!(format!("Counter sale {day}"));
    }
    Ok(input)
}

struct CounterSale;

impl WriteHandler for CounterSale {
    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: records::ORDER_KIND,
            id_pointer: "/id",
        })
    }
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = prepare::integer(v, "company_id")?;
            crate::authorize(c, s, company, MANAGE).await?;
            crate::authorize(c, s, company, CONFIRM).await?;
            crate::external::refuse_fields(v, "a counter sale")?;
            if v.get("lines")
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
            {
                return Err(bilibi_agent_api::invalid(
                    "lines",
                    "Add at least one line before posting a counter sale.",
                ));
            }
            let input = with_reference(c, s, company, v).await?;
            let mut review = preview_write(ORDER_POSTED, c, s, &input).await?;
            review["counter_sale"] = json!({
                "posts": "The order is confirmed and fully delivered in one step, so stock is issued and the customer invoice is prepared by the existing paths.",
                "delivery": "Every line is delivered in full."
            });
            Ok(review.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = prepare::integer(v, "company_id")?;
            // Fail early with the same words the order confirmation uses.
            crate::authorize(tx.sql(), s, company, MANAGE).await?;
            crate::authorize(tx.sql(), s, company, CONFIRM).await?;
            crate::external::refuse_fields(v, "a counter sale")?;

            let input = with_reference(tx.sql(), s, company, v).await?;
            let order = commit_write(ORDER_POSTED, tx, s, &input).await?;
            let order_id = id_of(&order)?;
            let order_number = order
                .get("number")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();

            let confirmed = commit_write(
                ORDER_CONFIRMED,
                tx,
                s,
                &json!({
                    "company_id": company,
                    "id": order_id,
                    "revision": revision_of(&order)?,
                    "status": "confirmed"
                }),
            )
            .await?;

            let delivery = commit_write(
                DELIVERY_CREATED,
                tx,
                s,
                &json!({
                    "company_id": company,
                    "order_id": order_id
                }),
            )
            .await?;
            let delivery_id = id_of(&delivery)?;
            let delivery_number = delivery
                .get("number")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();

            let delivered = commit_write(
                DELIVERY_DELIVERED,
                tx,
                s,
                &json!({
                    "company_id": company,
                    "id": delivery_id,
                    "revision": revision_of(&delivery)?,
                    "status": "delivered"
                }),
            )
            .await?;

            Ok(json!({
                "id": order_id,
                "number": order_number,
                "order": confirmed.get("record").cloned().unwrap_or(Value::Null),
                "delivery": {
                    "id": delivery_id,
                    "number": delivery_number,
                    "record": delivered.get("record").cloned().unwrap_or(Value::Null)
                }
            })
            .into())
        })
    }
}

pub(crate) const OPERATION: Operation = Operation {
    key: "commerce.sales.counter_sale.post",
    title: "Post a counter sale",
    summary: "Record a day's counter sales by item: makes the order, delivers it and prepares the invoice.",
    keywords: &[
        "sales", "commerce", "counter", "till", "daily", "walk-in", "retail", "pos", "post",
    ],
    capability: MANAGE,
    input: counter_schema,
    output,
    handler: Handler::SafeWrite(&CounterSale),
    channels: Channels::Every,
    step_up: &[],
};
