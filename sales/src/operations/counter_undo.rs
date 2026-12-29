//! Atomic full reversal of a posted counter sale (`commerce.sales.counter_sale.undo`).
//!
//! Creates and receives a sales return for every delivered line (so Factory
//! restores stock through `commerce/sales.return_received` v2), marks the
//! counter sale undone (`undone_return_id`) while preserving every order,
//! delivery, return and receipt number in append-only history, and records
//! `commerce/sales.counter_sale_undone` v1 so Finance reverses the invoice and
//! tender receipts.
mod policy;

use super::{apply_prepared, services, Write};
use crate::{
    counter_settings::check_company_writable,
    plan_refs,
    prepare::{integer, optional_text},
    returns, Record, MODULE,
};
use bilibi_agent_api::{
    Channels, Definitions, Error, Handler, Operation, OperationClient, OperationFuture, Result,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::{Change, MutationTransaction};
use bilibi_events::NewEvent;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};

pub(crate) const OPERATION_KEY: &str = "commerce.sales.counter_sale.undo";
pub(crate) const COUNTER_SALE_UNDONE: &str = "commerce/sales.counter_sale_undone";
const DEFAULT_REASON: &str = "Counter sale undone";

fn format_refund_amount(amount: Decimal, scale: u32, currency_code: &str) -> String {
    let formatted = bilibi_locale::money_in_full(amount, scale);
    let currency = currency_code.trim();
    if currency.is_empty() {
        formatted
    } else {
        format!("{formatted} {currency}")
    }
}

fn capitalize_first(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

pub(crate) fn refund_instruction(tenders: &Value, currency_code: &str) -> String {
    let Some(items) = tenders.as_array().filter(|items| !items.is_empty()) else {
        return "Return recorded. Check how the customer paid before refunding.".into();
    };
    let mut cash = (Decimal::ZERO, 0_u32);
    let mut card = (Decimal::ZERO, 0_u32);
    let mut qr = (Decimal::ZERO, 0_u32);
    let mut unknown = false;
    for item in items {
        let Some(amount) = item["amount"]
            .as_str()
            .and_then(|raw| raw.trim().parse::<Decimal>().ok())
            .filter(|amount| *amount >= Decimal::ZERO)
        else {
            unknown = true;
            continue;
        };
        if amount.is_zero() {
            continue;
        }
        let target = match item["method"].as_str() {
            Some("cash") => &mut cash,
            Some("card") => &mut card,
            Some("qr") => &mut qr,
            _ => {
                unknown = true;
                continue;
            }
        };
        let Some(sum) = target.0.checked_add(amount) else {
            unknown = true;
            continue;
        };
        target.0 = sum;
        target.1 = target.1.max(amount.scale());
    }
    let fmt = |(amount, scale): (Decimal, u32)| {
        (amount > Decimal::ZERO).then(|| format_refund_amount(amount, scale, currency_code))
    };
    let mut steps = Vec::new();
    if let Some(amount) = fmt(cash) {
        steps.push(format!("give back {amount} in cash"));
    }
    if let Some(amount) = fmt(card) {
        steps.push(format!("refund {amount} at the card terminal"));
    }
    if let Some(amount) = fmt(qr) {
        steps.push(format!("refund {amount} through the QR provider"));
    }
    if unknown {
        if steps.is_empty() {
            return "Return recorded. Check how the customer paid before refunding.".into();
        }
        steps.push("check the remaining payment before refunding".into());
    }
    match steps.as_slice() {
        [] => "Return recorded. No refund is due.".into(),
        [only] => format!("Return recorded. {}.", capitalize_first(only)),
        [first, second] => format!(
            "Return recorded. {} and {}.",
            capitalize_first(first),
            second
        ),
        [first, middle @ .., last] => format!(
            "Return recorded. {}, {} and {}.",
            capitalize_first(first),
            middle.join(", "),
            last
        ),
    }
}

fn input_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id"],
        "properties": {
            "company_id": { "type": "integer", "minimum": 1 },
            "id": {
                "type": "integer",
                "minimum": 1,
                "description": "Internal sales order ID of the counter sale (or pass number instead)."
            },
            "number": {
                "type": "string",
                "maxLength": 32,
                "description": "User-facing sales order number (for example \"42\" or \"#42\") when id is omitted."
            },
            "reason": {
                "type": "string",
                "maxLength": 500,
                "description": "Required for sellers. Optional for Sales supervisors. Recorded on the return and in history."
            }
        }
    })
}

fn output_schema() -> Value {
    json!({
        "type": "object",
        "required": ["id", "number", "undone", "return", "original_tenders"],
        "properties": {
            "id": { "type": "integer" },
            "number": { "type": "string" },
            "undone": { "type": "boolean" },
            "currency_code": { "type": "string" },
            "original_tenders": { "type": "array", "description": "Payments on the original sale. Commit records the return. Give back any applied cash amount, refund any card payment at the terminal and refund any QR payment through the QR provider." },
            "return": {
                "type": "object",
                "required": ["id", "number", "record"],
                "properties": {
                    "id": { "type": "integer" },
                    "number": { "type": "string" },
                    "record": { "type": "object" }
                }
            }
        }
    })
}

pub(crate) enum Offer {
    Unavailable,
    Supervisor,
    Seller,
    Refused(String),
}

pub(crate) async fn offer(c: &dyn OperationClient, s: &Scope, company: i64, id: i64) -> Offer {
    let order = match validate_order(c, s, company, &json!({"id": id}), false).await {
        Ok((order, _)) => order,
        Err(Error::InvalidInput(_) | Error::NotFound) => return Offer::Unavailable,
        Err(_) => {
            return Offer::Refused(
                "Could not check this sale. Reload the page and try again.".into(),
            );
        }
    };
    let result: Result<policy::Authority> = async {
        let authority = policy::authorize(c, s, company, false).await?;
        if matches!(authority, policy::Authority::Seller) {
            policy::check_seller(c, s, company, order.id).await?;
        }
        Ok(authority)
    }
    .await;
    match result {
        Ok(policy::Authority::Supervisor) => Offer::Supervisor,
        Ok(policy::Authority::Seller) => Offer::Seller,
        Err(Error::InvalidInput(fields)) => {
            Offer::Refused(fields.into_values().flatten().collect::<Vec<_>>().join(" "))
        }
        Err(Error::Forbidden | Error::Backend(bilibi_database::Error::Forbidden)) => {
            Offer::Refused("Ask a Sales supervisor to undo this sale.".into())
        }
        Err(_) => {
            Offer::Refused("Could not check this sale. Reload the page and try again.".into())
        }
    }
}

fn reason(v: &Value, authority: policy::Authority) -> Result<String> {
    match authority {
        policy::Authority::Seller => crate::prepare::required(v, "reason", 500),
        policy::Authority::Supervisor => {
            Ok(optional_text(v, "reason", 500)?.unwrap_or_else(|| DEFAULT_REASON.into()))
        }
    }
}

async fn validate_order(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    v: &Value,
    lock: bool,
) -> Result<(Record, i64)> {
    check_company_writable(c, s, company, lock).await?;
    let order = plan_refs::resolve_document(c, s.tenant(), company, "order", v).await?;
    if crate::external::is_marked(&order) {
        return Err(crate::external::master("id"));
    }
    if !order.is_counter_order() {
        return Err(bilibi_agent_api::invalid(
            "id",
            "Only counter sales can be undone in one step. Create a sales return for other orders.",
        ));
    }
    if order.status != "confirmed" {
        return Err(bilibi_agent_api::invalid(
            "id",
            "Only a confirmed counter sale can be undone.",
        ));
    }
    if let Some(ref ret_num) = order.undone_return_number {
        return Err(bilibi_agent_api::invalid(
            "id",
            format!(
                "Counter sale #{} was already undone by sales return #{ret_num}.",
                order.code
            ),
        ));
    }
    if order.undone_return_id.is_some() {
        return Err(bilibi_agent_api::invalid(
            "id",
            format!("Counter sale #{} was already undone.", order.code),
        ));
    }
    if lock {
        // Serialize concurrent undo calls on the order row.
        let locked = c
            .query_opt(
                "SELECT undone_return_id FROM commerce_sales_documents \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind='order' FOR UPDATE",
                &[&s.tenant(), &company, &order.id],
            )
            .await?
            .ok_or(Error::NotFound)?;
        if locked.get::<_, Option<i64>>(0).is_some() {
            return Err(bilibi_agent_api::invalid(
                "id",
                format!("Counter sale #{} was already undone.", order.code),
            ));
        }
    }
    let existing_returns = returns::quantities(c, s, company, order.id).await?;
    if !existing_returns.is_empty() {
        return Err(bilibi_agent_api::invalid(
            "id",
            "This sale already has a return. Check Sales returns for the remaining items.",
        ));
    }
    let delivery_id = c
        .query_opt(
            "SELECT id FROM commerce_sales_documents \
             WHERE tenant_id=$1 AND company_id=$2 AND kind='delivery' \
               AND (facts->>'order_id')::bigint=$3 AND status='delivered' \
             ORDER BY id LIMIT 1",
            &[&s.tenant(), &company, &order.id],
        )
        .await?
        .map(|row| row.get::<_, i64>(0));
    let delivery_id = delivery_id.ok_or_else(|| {
        bilibi_agent_api::invalid("id", "This counter sale has no delivered items to undo.")
    })?;
    Ok((order, delivery_id))
}

async fn validate_target(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    v: &Value,
    lock: bool,
) -> Result<(Record, policy::Authority, i64)> {
    let authority = policy::authorize(c, s, company, true).await?;
    let (order, delivery_id) = validate_order(c, s, company, v, lock).await?;
    if matches!(authority, policy::Authority::Seller) {
        policy::check_seller(c, s, company, order.id).await?;
    }
    Ok((order, authority, delivery_id))
}

struct CounterUndo;

impl WriteHandler for CounterUndo {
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
            let company = integer(v, "company_id")?;
            let (order, authority, delivery_id) = validate_target(c, s, company, v, false).await?;
            let reason = reason(v, authority)?;
            Ok(json!({
                "company_id": company,
                "id": order.id,
                "number": order.code,
                "delivery_id": delivery_id,
                "reason": reason,
                "subtotal": order.facts["subtotal"],
                "tax_total": order.facts["tax_total"],
                "total": order.facts["total"],
                "currency_code": order.facts["currency_code"],
                "original_tenders": order.facts.get("tenders").cloned().unwrap_or_else(|| json!([])),
            })
            .into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = integer(v, "company_id")?;
            let (order, authority, delivery_id) =
                validate_target(tx.sql(), s, company, v, true).await?;
            let reason = reason(v, authority)?;

            let prepared = Write("return.create")
                .prepare_authorized(
                    tx.sql(),
                    s,
                    &json!({
                        "company_id": company,
                        "order_id": order.id,
                        "reference": format!("Undo counter sale #{}", order.code),
                        "reason": reason,
                    }),
                    Some(tx),
                )
                .await?;
            let created_return = apply_prepared(tx, s, prepared).await?;
            let return_id = created_return["id"]
                .as_i64()
                .ok_or(bilibi_database::Error::Internal)?;
            let return_number = created_return["number"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let return_rev = created_return["record"]["revision"]
                .as_i64()
                .ok_or(bilibi_database::Error::Internal)?;

            let prepared = Write("return.transition")
                .prepare_authorized(
                    tx.sql(),
                    s,
                    &json!({
                        "company_id": company,
                        "id": return_id,
                        "revision": return_rev,
                        "status": "received",
                        "reason": reason,
                    }),
                    Some(tx),
                )
                .await?;
            let received_return = apply_prepared(tx, s, prepared).await?;

            let tenant = s.tenant();
            let order_id = order.id;
            let user = s.user();
            let impersonator = s.impersonator().map(|op| op.user());
            let history_note = format!("Undone by sales return #{return_number}");
            let return_num_for_audit = return_number.clone();

            tx.mutate(move |sql| {
                Box::pin(async move {
                    let updated = sql
                        .query_opt(
                            "UPDATE commerce_sales_documents \
                             SET undone_return_id=$4, revision=revision+1 \
                             WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind='order' AND undone_return_id IS NULL \
                             RETURNING revision",
                            &[&tenant, &company, &order_id, &return_id],
                        )
                        .await?;
                    let Some(updated) = updated else {
                        return Err(bilibi_database::Error::Conflict);
                    };
                    let new_revision: i64 = updated.try_get(0)?;
                    let hist = sql
                        .query_one(
                            "INSERT INTO commerce_sales_history \
                             (tenant_id, company_id, document_id, from_status, to_status, user_id, impersonator_id, reason) \
                             VALUES ($1, $2, $3, 'confirmed', 'confirmed', $4, $5, $6) RETURNING id",
                            &[
                                &tenant,
                                &company,
                                &order_id,
                                &user,
                                &impersonator,
                                &history_note,
                            ],
                        )
                        .await?;
                    let hist_id: i64 = hist.try_get(0)?;
                    Ok((
                        (),
                        vec![
                            Change {
                                kind: "commerce.sales.order".into(),
                                id: order_id,
                                old: json!({ "undone_return_id": null }),
                                new: json!({
                                    "undone": true,
                                    "undone_return_id": return_id,
                                    "undone_return_number": return_num_for_audit,
                                    "revision": new_revision,
                                }),
                            },
                            Change {
                                kind: "commerce.sales.history".into(),
                                id: hist_id,
                                old: json!({}),
                                new: json!({
                                    "document_id": order_id,
                                    "from_status": "confirmed",
                                    "to_status": "confirmed",
                                    "reason": history_note,
                                    "user_id": user,
                                    "impersonator_id": impersonator,
                                }),
                            },
                        ],
                    ))
                })
            })
            .await?;

            let tenders = order
                .facts
                .get("tenders")
                .cloned()
                .unwrap_or_else(|| json!([]));
            services()?
                .events
                .record(
                    tx,
                    NewEvent {
                        name: COUNTER_SALE_UNDONE,
                        subject: &format!("order:{order_id}"),
                        key: &format!("counter_sale:{order_id}:undone"),
                        payload: json!({
                            "company_id": company,
                            "order_id": order_id,
                            "order_number": order.code,
                            "delivery_id": delivery_id,
                            "return_id": return_id,
                            "return_number": return_number,
                            "customer_kind": order.facts["customer_kind"],
                            "customer_id": order.facts["customer_id"],
                            "customer_code": order.facts["customer_code"],
                            "currency_code": order.facts["currency_code"],
                            "subtotal": order.facts["subtotal"],
                            "tax_total": order.facts["tax_total"],
                            "total": order.facts["total"],
                            "tenders": tenders,
                        }),
                    },
                )
                .await?;

            Ok(json!({
                "id": order_id,
                "number": order.code,
                "undone": true,
                "currency_code": order.facts["currency_code"],
                "original_tenders": tenders,
                "return": {
                    "id": return_id,
                    "number": return_number,
                    "record": received_return.get("record").cloned().unwrap_or(Value::Null),
                }
            })
            .into())
        })
    }
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "commerce/sales.counter_undo",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Definitions {
            operations: &[Operation {
                key: OPERATION_KEY,
                title: "Undo a counter sale",
                summary: "Undo a counter sale in full. Sellers need a reason and must meet the company undo policy. Sales supervisors can undo any eligible sale.",
                keywords: &["commerce", "sales", "counter", "undo", "reverse", "return", "void"],
                // Neither grant pair implies the other. The handler proves one
                // pair against the issuing company before reading the order.
                capability: bilibi_agent_api::SIGNED_IN,
                input: input_schema,
                output: output_schema,
                handler: Handler::SafeWrite(&CounterUndo),
                channels: Channels::Every,
                step_up: &[],
            }],
            guides: &[],
        },
    )
}

#[cfg(test)]
mod tests {
    use super::refund_instruction;
    use serde_json::json;

    #[test]
    fn cash_sale_uses_applied_amount_not_tendered() {
        let tenders = json!([{
            "method": "cash",
            "amount": "48.50",
            "tendered_amount": "50.00",
            "change_amount": "1.50"
        }]);
        assert_eq!(
            refund_instruction(&tenders, "MYR"),
            "Return recorded. Give back 48.50 MYR in cash."
        );
    }

    #[test]
    fn split_sales_list_each_refund_amount() {
        let cash_card = json!([
            {"method": "cash", "amount": "20.00", "tendered_amount": "50.00", "change_amount": "30.00"},
            {"method": "card", "amount": "28.50"}
        ]);
        assert_eq!(
            refund_instruction(&cash_card, "MYR"),
            "Return recorded. Give back 20.00 MYR in cash and refund 28.50 MYR at the card terminal."
        );

        let cash_qr = json!([
            {"method": "cash", "amount": "20.00"},
            {"method": "qr", "amount": "28.50"}
        ]);
        assert_eq!(
            refund_instruction(&cash_qr, "MYR"),
            "Return recorded. Give back 20.00 MYR in cash and refund 28.50 MYR through the QR provider."
        );

        let card_qr = json!([
            {"method": "card", "amount": "20.00"},
            {"method": "qr", "amount": "28.50"}
        ]);
        assert_eq!(
            refund_instruction(&card_qr, "MYR"),
            "Return recorded. Refund 20.00 MYR at the card terminal and refund 28.50 MYR through the QR provider."
        );

        let all_three = json!([
            {"method": "cash", "amount": "10.00"},
            {"method": "card", "amount": "20.00"},
            {"method": "qr", "amount": "18.50"}
        ]);
        assert_eq!(
            refund_instruction(&all_three, "MYR"),
            "Return recorded. Give back 10.00 MYR in cash, refund 20.00 MYR at the card terminal and refund 18.50 MYR through the QR provider."
        );
    }

    #[test]
    fn single_card_qr_zero_empty_and_currency_scales() {
        assert_eq!(
            refund_instruction(&json!([{"method": "card", "amount": "1250.50"}]), "MYR"),
            "Return recorded. Refund 1,250.50 MYR at the card terminal."
        );
        assert_eq!(
            refund_instruction(&json!([{"method": "qr", "amount": "300"}]), "JPY"),
            "Return recorded. Refund 300 JPY through the QR provider."
        );
        assert_eq!(
            refund_instruction(&json!([{"method": "cash", "amount": "12.345"}]), "KWD"),
            "Return recorded. Give back 12.345 KWD in cash."
        );
        assert_eq!(
            refund_instruction(&json!([{"method": "cash", "amount": "0.00"}]), "MYR"),
            "Return recorded. No refund is due."
        );
        assert_eq!(
            refund_instruction(&json!([]), "MYR"),
            "Return recorded. Check how the customer paid before refunding."
        );
        assert_eq!(
            refund_instruction(&json!([{"method": "voucher", "amount": "10.00"}]), "MYR"),
            "Return recorded. Check how the customer paid before refunding."
        );
    }
}
