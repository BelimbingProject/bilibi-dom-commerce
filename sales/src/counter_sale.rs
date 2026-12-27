//! Counter sale: walk-in or named buyer, tax-inclusive or tax-exclusive lines,
//! optional cash/card/QR tenders with cash change, posted and delivered in one go.
//!
//! A counter sale is not a second ledger. It drives the existing document
//! path inside one transaction: create and confirm a sales order, then create
//! and deliver its delivery order. Stock issue (Factory) and invoice creation
//! and tender settlement (Finance) follow from the events recorded on commit.
use crate::{
    counter_settings, counter_tenders,
    operations::{commit_write, preview_on_tx, preview_write, schema, services},
    prepare, product_rules, records, CONFIRM, MANAGE, MODULE,
};
use bilibi_agent_api::{
    Channels, CreatedRecord, Handler, Operation, OperationClient, OperationFuture, Result,
    WriteHandler,
};
use bilibi_database::MutationTransaction;
use bilibi_events::NewEvent;
use bilibi_party_ids::OrganisationId;
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::HashMap, str::FromStr};

pub(crate) const COUNTER_SALE_POSTED: &str = "commerce/sales.counter_sale_posted";

const COUNTER_CREATED: &str = "counter.create";
const ORDER_CONFIRMED: &str = "order.transition";
const DELIVERY_CREATED: &str = "delivery.create";
const DELIVERY_DELIVERED: &str = "delivery.transition";

fn counter_schema() -> Value {
    let mut schema = schema("order.create");
    if let Some(properties) = schema["properties"].as_object_mut() {
        // A counter sale always starts a new order; it cannot copy a quotation.
        properties.remove("quotation_id");
        properties.remove("quotation_number");
        properties.insert(
            "prices_include_tax".into(),
            json!({
                "type": "boolean",
                "description": "Whether unit prices on this counter sale include tax."
            }),
        );
        properties.insert("tenders".into(), counter_tenders::schema());
        properties.insert(
            "expected_lines".into(),
            json!({
                "type": "array",
                "description": "Line pricing reviewed by the cashier, in sale line order. Requires currency_code and prices_include_tax, and expected_walk_in when no customer is selected.",
                "items": {
                    "type": "object",
                    "required": ["product_id", "quantity", "unit_price", "tax_rate"],
                    "properties": {
                        "product_id": {"type": "integer", "minimum": 1},
                        "quantity": {"type": "string", "maxLength": 30},
                        "unit_price": {"type": "string", "maxLength": 30},
                        "tax_code": {"type": "string", "maxLength": 50, "nullable": true},
                        "tax_rate": {"type": "string", "maxLength": 30}
                    }
                }
            }),
        );
        properties.insert(
            "expected_walk_in".into(),
            json!({
                "type": "object",
                "nullable": true,
                "description": "Reviewed walk-in customer identity. Use null if the default walk-in person still needs to be created.",
                "required": ["kind", "id"],
                "properties": {
                    "kind": {"type": "string", "enum": ["company", "person"]},
                    "id": {"type": "integer", "minimum": 1}
                }
            }),
        );
    }
    schema["required"] = json!(["company_id", "lines"]);
    schema
}

fn output() -> Value {
    json!({
        "type": "object",
        "required": ["id", "number", "order", "delivery", "receipt_url"],
        "properties": {
            "id": {"type": "integer", "description": "The confirmed sales order ID."},
            "number": {"type": "string", "description": "The sales order number."},
            "receipt_url": {"type": "string", "description": "The 80 mm counter receipt PDF download path."},
            "change_due": {"type": "string", "nullable": true, "description": "Cash change due to the buyer when cash tendered exceeds applied cash."},
            "tenders": {"type": "array", "description": "Resolved payment tenders recorded on the counter sale."},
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

fn id_of(v: &Value) -> Result<i64> {
    v.get("id")
        .and_then(Value::as_i64)
        .ok_or_else(|| bilibi_database::Error::Internal.into())
}

fn revision_of(v: &Value) -> Result<i64> {
    v.get("record")
        .and_then(|r| r.get("revision"))
        .and_then(Value::as_i64)
        .ok_or_else(|| bilibi_database::Error::Internal.into())
}

fn check_reviewed_basket(input: &Value, facts: &Value) -> Result<()> {
    if let Some(expected) = input.get("expected_walk_in") {
        let kind = facts["customer_kind"]
            .as_str()
            .ok_or(bilibi_database::Error::Internal)?;
        let id = facts["customer_id"]
            .as_i64()
            .ok_or(bilibi_database::Error::Internal)?;
        counter_settings::check_expected_walk_in(expected, (id > 0).then_some((kind, id)))?;
    }
    let Some(expected) = input.get("expected_lines") else {
        return Ok(());
    };
    let decimal = |line: &Value, field: &str| Decimal::from_str(prepare::text(line, field)).ok();
    let tax_code = |line: &Value| crate::tax::code_key(line["tax_code"].as_str());
    let matches = expected
        .as_array()
        .zip(facts["lines"].as_array())
        .is_some_and(|(expected, actual)| {
            expected.len() == actual.len()
                && expected.iter().zip(actual).all(|(shown, prepared)| {
                    shown["product_id"] == prepared["product_id"]
                        && tax_code(shown) == tax_code(prepared)
                        && ["quantity", "unit_price", "tax_rate"].iter().all(|field| {
                            decimal(shown, field)
                                .is_some_and(|value| decimal(prepared, field) == Some(value))
                        })
                })
        });
    if !matches {
        return Err(bilibi_agent_api::invalid(
            "lines",
            "Check the updated basket before paying.",
        ));
    }
    Ok(())
}

async fn resolve_default_currency(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    tx: Option<&MutationTransaction<'_>>,
) -> Result<String> {
    let svc = services()?;
    let org = OrganisationId::new(company).ok();
    let base = if let Some(tx) = tx {
        match svc.currencies.base(tx.sql(), scope, org).await? {
            Some(curr) => Some(curr.code),
            None => svc
                .currencies
                .base(tx.sql(), scope, None)
                .await?
                .map(|c| c.code),
        }
    } else if let Some(sql) = c.transaction() {
        match svc.currencies.base(sql, scope, org).await? {
            Some(curr) => Some(curr.code),
            None => svc.currencies.base(sql, scope, None).await?.map(|c| c.code),
        }
    } else {
        let sql = c.sql_client().await?;
        match svc.currencies.base(sql, scope, org).await? {
            Some(curr) => Some(curr.code),
            None => svc.currencies.base(sql, scope, None).await?.map(|c| c.code),
        }
    };
    base.ok_or_else(|| {
        bilibi_agent_api::invalid(
            "currency_code",
            "Choose a currency, or set a base currency on Currencies.",
        )
    })
}

/// Fill counter defaults (reference, currency, `prices_include_tax`, per-product
/// and company default tax codes, and standalone 0% rate fallback) onto a copy
/// of `v` so preview and commit run the same preparation contract.
async fn enrich_counter_input(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    v: &Value,
    tx: Option<&MutationTransaction<'_>>,
) -> Result<Value> {
    let mut input = v.clone();
    if let Some(object) = input.as_object_mut() {
        object.remove("_resolved_tenders");
    }
    if prepare::text(&input, "reference").is_empty() {
        let day = match prepare::text(&input, "price_on") {
            "" => prepare::today(c, scope, company).await?,
            day => day.to_owned(),
        };
        input["reference"] = json!(format!("Counter sale {day}"));
    }

    let has_kind = !prepare::text(&input, "customer_kind").is_empty();
    let has_code = !prepare::text(&input, "customer_code").is_empty();
    if has_kind != has_code {
        return Err(bilibi_agent_api::invalid(
            if has_kind {
                "customer_code"
            } else {
                "customer_kind"
            },
            "Provide both customer_kind and customer_code, or omit both to use the walk-in customer.",
        ));
    }

    if input.get("expected_lines").is_some() {
        prepare::required(&input, "currency_code", 3)?;
        if !input["prices_include_tax"].is_boolean() {
            return Err(bilibi_agent_api::invalid(
                "prices_include_tax",
                "Specify whether the reviewed prices include tax.",
            ));
        }
        if !has_code && input.get("expected_walk_in").is_none() {
            return Err(bilibi_agent_api::invalid(
                "expected_walk_in",
                "Specify the reviewed walk-in customer, or null to create the default person.",
            ));
        }
    }
    if has_code && input.get("expected_walk_in").is_some() {
        return Err(bilibi_agent_api::invalid(
            "expected_walk_in",
            "Omit the walk-in expectation when choosing a customer explicitly.",
        ));
    }

    if prepare::text(&input, "currency_code").is_empty() {
        let code = resolve_default_currency(c, scope, company, tx).await?;
        input["currency_code"] = json!(code);
    }

    let doc_inclusive = match input.get("prices_include_tax").and_then(Value::as_bool) {
        Some(flag) => flag,
        None => counter_settings::prices_include_tax(c, scope, company).await?,
    };
    input["prices_include_tax"] = json!(doc_inclusive);

    let svc = services()?;
    let catalog = if let Some(sql) = c.transaction() {
        svc.ports.tax_codes(sql, scope, company).await?
    } else if svc.ports.tax_codes_available() {
        let sql = c.sql_client().await?;
        svc.ports.tax_codes(sql, scope, company).await?
    } else {
        None
    };
    let rules = product_rules::list_product_rules(c, scope.tenant(), company).await?;
    let rule_tax: HashMap<i64, String> = rules
        .into_iter()
        .filter_map(|r| Some((r.product_id, r.default_tax_code?)))
        .collect();
    let company_tax = counter_settings::default_tax_code(c, scope, company).await?;

    if let Some(lines) = input.get_mut("lines").and_then(Value::as_array_mut) {
        for line in lines {
            if !line.is_object() {
                continue;
            }
            let code_blank = prepare::text(line, "tax_code").is_empty();
            let rate_blank = prepare::text(line, "tax_rate").is_empty();
            if code_blank && rate_blank {
                if let Some(codes) = catalog.as_deref() {
                    if line.get("tax_code").is_none() {
                        let product = line["product_id"]
                            .as_i64()
                            .and_then(|pid| rule_tax.get(&pid))
                            .map(String::as_str);
                        if let Some(code) =
                            crate::tax::default_tax(codes, product, company_tax.as_deref())
                        {
                            line["tax_code"] = json!(code.code);
                        }
                    }
                } else {
                    line["tax_rate"] = json!("0");
                }
            }
        }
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
            let input = enrich_counter_input(c, s, company, v, None).await?;
            let mut review = preview_write(COUNTER_CREATED, c, s, &input).await?;
            check_reviewed_basket(&input, &review["facts"])?;
            let currency_code = prepare::text(&review["facts"], "currency_code");
            let total = Decimal::from_str(prepare::text(&review["facts"], "total"))
                .map_err(|_| bilibi_database::Error::Internal)?;
            let svc = services()?;
            let curr = if let Some(sql) = c.transaction() {
                prepare::currency(sql, s, currency_code, &svc.currencies).await?
            } else {
                let sql = c.sql_client().await?;
                svc.currencies
                    .get(sql, s, currency_code)
                    .await?
                    .ok_or_else(|| {
                        bilibi_agent_api::invalid("currency_code", "Choose a known currency.")
                    })?
            };
            let resolved_tenders = counter_tenders::resolve(v, total, &curr.code, curr.places())?;
            review["counter_sale"] = json!({
                "posts": "The order is confirmed and delivered in one step.",
                "delivery": "Every line is delivered in full.",
                "prices_include_tax": input["prices_include_tax"],
                "tenders": resolved_tenders.as_ref().map(|t| &t.items),
                "change_due": resolved_tenders.as_ref().map(|t| t.change_due.to_string()),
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
            // Fail early with the same words order confirmation uses.
            crate::authorize(tx.sql(), s, company, MANAGE).await?;
            crate::authorize(tx.sql(), s, company, CONFIRM).await?;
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

            let mut input = enrich_counter_input(tx.sql(), s, company, v, Some(tx)).await?;
            if prepare::text(&input, "customer_code").is_empty() {
                let walk_in = counter_settings::resolve_or_create_walk_in(
                    tx,
                    s,
                    company,
                    input.get("expected_walk_in"),
                )
                .await?;
                if input.get("expected_walk_in").is_some() {
                    input["expected_walk_in"] = json!({"kind": walk_in.kind, "id": walk_in.id});
                }
                input["customer_kind"] = json!(walk_in.kind);
                input["customer_code"] = json!(walk_in.code);
            }

            // Preview on the open transaction to compute exact rounded order total
            // and validate tenders before writing the draft order.
            let preview_doc = preview_on_tx(COUNTER_CREATED, tx, s, &input).await?;
            check_reviewed_basket(&input, &preview_doc["facts"])?;
            let currency_code = prepare::text(&preview_doc["facts"], "currency_code").to_owned();
            let total = Decimal::from_str(prepare::text(&preview_doc["facts"], "total"))
                .map_err(|_| bilibi_database::Error::Internal)?;
            let svc = services()?;
            let curr = prepare::currency(tx.sql(), s, &currency_code, &svc.currencies).await?;
            let resolved_tenders = counter_tenders::resolve(v, total, &curr.code, curr.places())?;
            if let Some(ref t) = resolved_tenders {
                input["_resolved_tenders"] = json!({
                    "items": t.items,
                    "tendered_total": t.tendered_total.to_string(),
                    "paid_total": t.paid_total.to_string(),
                    "change_due": t.change_due.to_string(),
                    "summary": t.summary,
                });
            }

            let order = commit_write(COUNTER_CREATED, tx, s, &input).await?;
            check_reviewed_basket(&input, &order["record"]["facts"])?;
            // Writing resolves prices again. Roll back before confirmation if
            // the result differs from the payment validated against the preview.
            if let Some(tenders) = resolved_tenders {
                let posted = prepare::text(&order["record"]["facts"], "total");
                if Decimal::from_str(posted).ok() != Some(tenders.paid_total) {
                    return Err(bilibi_agent_api::invalid(
                        "tenders",
                        "Check the updated total before paying.",
                    ));
                }
            }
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

            let confirmed_record = confirmed.get("record").cloned().unwrap_or(Value::Null);
            let facts = &confirmed_record["facts"];
            let tenders_val = facts.get("tenders").cloned().unwrap_or_else(|| json!([]));
            let change_due_val = facts.get("change_due").cloned().unwrap_or(Value::Null);

            svc.events
                .record(
                    tx,
                    NewEvent {
                        name: COUNTER_SALE_POSTED,
                        subject: &format!("order:{order_id}"),
                        key: &format!("counter_sale:{order_id}"),
                        payload: json!({
                            "company_id": company,
                            "order_id": order_id,
                            "order_number": order_number,
                            "delivery_id": delivery_id,
                            "delivery_number": delivery_number,
                            "customer_kind": facts["customer_kind"],
                            "customer_id": facts["customer_id"],
                            "customer_code": facts["customer_code"],
                            "currency_code": facts["currency_code"],
                            "prices_include_tax": facts["prices_include_tax"],
                            "subtotal": facts["subtotal"],
                            "tax_total": facts["tax_total"],
                            "total": facts["total"],
                            "tenders": tenders_val,
                            "paid_total": facts.get("paid_total").cloned().unwrap_or(Value::Null),
                            "change_due": change_due_val,
                        }),
                    },
                )
                .await?;

            let receipt_url = format!("/commerce/sales-orders/{order_id}/receipt.pdf");
            Ok(json!({
                "id": order_id,
                "number": order_number,
                "receipt_url": receipt_url,
                "tenders": tenders_val,
                "change_due": change_due_val,
                "order": confirmed_record,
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
    summary: "Record a counter sale with optional walk-in default, tax-inclusive shelf prices, cash/card/QR tenders and an 80 mm receipt.",
    keywords: &[
        "sales",
        "commerce",
        "counter",
        "till",
        "daily",
        "walk-in",
        "retail",
        "pos",
        "post",
        "cash",
        "card",
        "qr",
        "receipt",
        "ring up a sale",
        "sell over the counter",
    ],
    capability: MANAGE,
    input: counter_schema,
    output,
    handler: Handler::SafeWrite(&CounterSale),
    channels: Channels::Every,
    step_up: &[],
};
