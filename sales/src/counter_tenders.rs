//! Counter payment tenders, split-tender validation and cash change due.
use crate::prepare::{optional_text, text};
use bilibi_agent_api::Result;
use bilibi_currency::Places;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::str::FromStr;

pub(crate) struct ResolvedTenders {
    pub items: Vec<Value>,
    pub tendered_total: Decimal,
    pub paid_total: Decimal,
    pub change_due: Decimal,
    pub summary: String,
}

pub(crate) fn method_label(method: &str, malay: bool) -> &'static str {
    match (malay, method) {
        (false, "cash") => "Cash",
        (false, "card") => "Card",
        (false, "qr") => "QR",
        (false, _) => "Other",
        (true, "cash") => "Tunai",
        (true, "card") => "Kad",
        (true, "qr") => "QR",
        (true, _) => "Lain-lain",
    }
}

fn parse_method(raw: &str) -> Result<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "cash" => Ok("cash"),
        "card" => Ok("card"),
        "qr" => Ok("qr"),
        "other" => Ok("other"),
        _ => Err(bilibi_agent_api::invalid(
            "tenders",
            "Choose a payment method: cash, card, qr or other.",
        )),
    }
}

fn parse_optional_money(item: &Value, key: &str, places: Places) -> Result<Option<Decimal>> {
    let Some(raw) = optional_text(item, key, 30)? else {
        return Ok(None);
    };
    let parsed = Decimal::from_str(&raw)
        .map_err(|_| bilibi_agent_api::invalid("tenders", "Enter a valid payment amount."))?;
    if parsed < Decimal::ZERO || parsed > Decimal::from(999_999_999_i64) {
        return Err(bilibi_agent_api::invalid(
            "tenders",
            "Enter a non-negative payment amount.",
        ));
    }
    places
        .check(parsed)
        .map(Some)
        .map_err(|err| bilibi_agent_api::invalid("tenders", err.to_string()))
}

pub(crate) fn schema() -> Value {
    json!({
        "type": "array",
        "description": "Payment tenders collected at the counter (cash, card, QR or other).",
        "items": {
            "type": "object",
            "required": ["method"],
            "properties": {
                "method": {
                    "type": "string",
                    "enum": ["cash", "card", "qr", "other"],
                    "description": "Payment method."
                },
                "amount": {
                    "type": "string",
                    "maxLength": 30,
                    "description": "Amount applied to this sale, defaulting to the remaining balance due when omitted."
                },
                "tendered_amount": {
                    "type": "string",
                    "maxLength": 30,
                    "description": "Cash handed over by the buyer when larger than the amount applied."
                },
                "reference": {
                    "type": "string",
                    "maxLength": 100,
                    "nullable": true,
                    "description": "Optional terminal approval code or payment reference."
                }
            }
        }
    })
}

/// Validate and normalize optional `tenders` against the rounded `order_total`.
pub(crate) fn resolve(
    v: &Value,
    order_total: Decimal,
    currency_code: &str,
    places: Places,
) -> Result<Option<ResolvedTenders>> {
    let Some(raw) = v.get("tenders").filter(|raw| !raw.is_null()) else {
        return Ok(None);
    };
    let list = raw
        .as_array()
        .ok_or_else(|| bilibi_agent_api::invalid("tenders", "Provide tenders as a list."))?;
    if list.is_empty() {
        return Err(bilibi_agent_api::invalid(
            "tenders",
            "Add at least one payment tender, or omit tenders.",
        ));
    }
    if list.len() > 10 {
        return Err(bilibi_agent_api::invalid(
            "tenders",
            "Use up to 10 payment tenders.",
        ));
    }

    let order_total = places
        .check(order_total)
        .map_err(|_| bilibi_database::Error::Internal)?;

    // First pass: parse explicit amounts so one omitted amount can take the remainder.
    struct Draft<'a> {
        method: &'static str,
        amount: Option<Decimal>,
        tendered: Option<Decimal>,
        reference: Option<String>,
        raw: &'a Value,
    }
    let mut drafts = Vec::with_capacity(list.len());
    let mut explicit_sum = Decimal::ZERO;
    let mut omitted_count = 0usize;
    for item in list {
        if !item.is_object() {
            return Err(bilibi_agent_api::invalid(
                "tenders",
                "Each tender must be an object with a payment method.",
            ));
        }
        for key in item.as_object().expect("checked object").keys() {
            if !matches!(
                key.as_str(),
                "method" | "amount" | "tendered_amount" | "reference"
            ) {
                return Err(bilibi_agent_api::invalid(
                    "tenders",
                    format!("Unknown tender field '{key}'."),
                ));
            }
        }
        let method = parse_method(text(item, "method"))?;
        let amount = parse_optional_money(item, "amount", places)?;
        let tendered = parse_optional_money(item, "tendered_amount", places)?;
        let reference = optional_text(item, "reference", 100)?;
        if let Some(a) = amount {
            explicit_sum = explicit_sum.checked_add(a).ok_or_else(|| {
                bilibi_agent_api::invalid("tenders", "Payment total is too large.")
            })?;
        } else {
            omitted_count += 1;
        }
        drafts.push(Draft {
            method,
            amount,
            tendered,
            reference,
            raw: item,
        });
    }
    if omitted_count > 1 {
        return Err(bilibi_agent_api::invalid(
            "tenders",
            "Enter an amount on each split tender.",
        ));
    }

    let mut items = Vec::with_capacity(drafts.len());
    let mut tendered_total = Decimal::ZERO;
    let mut paid_total = Decimal::ZERO;
    let mut change_due = Decimal::ZERO;
    let mut change_lines = 0usize;
    let mut methods_seen: Vec<&'static str> = Vec::new();

    for (idx, draft) in drafts.into_iter().enumerate() {
        let remaining = (order_total - explicit_sum).max(Decimal::ZERO);
        let amount = match draft.amount {
            Some(a) => a,
            None => {
                let _ = draft.raw;
                places
                    .check(remaining)
                    .map_err(|_| bilibi_database::Error::Internal)?
            }
        };
        if order_total > Decimal::ZERO && amount <= Decimal::ZERO {
            return Err(bilibi_agent_api::invalid(
                "tenders",
                "Each payment tender must be above zero.",
            ));
        }
        let tendered = draft.tendered.unwrap_or(amount);
        if tendered < amount {
            return Err(bilibi_agent_api::invalid(
                "tenders",
                "Cash tendered cannot be less than the amount applied.",
            ));
        }
        let change = places
            .check(tendered - amount)
            .map_err(|_| bilibi_database::Error::Internal)?;
        if change > Decimal::ZERO {
            if draft.method != "cash" {
                return Err(bilibi_agent_api::invalid(
                    "tenders",
                    "Only cash tenders can exceed the amount due and return change.",
                ));
            }
            change_lines += 1;
            if change_lines > 1 {
                return Err(bilibi_agent_api::invalid(
                    "tenders",
                    "Include change on at most one cash tender.",
                ));
            }
        }
        tendered_total = tendered_total
            .checked_add(tendered)
            .ok_or_else(|| bilibi_agent_api::invalid("tenders", "Payment total is too large."))?;
        paid_total = paid_total
            .checked_add(amount)
            .ok_or_else(|| bilibi_agent_api::invalid("tenders", "Payment total is too large."))?;
        change_due = change_due
            .checked_add(change)
            .ok_or_else(|| bilibi_agent_api::invalid("tenders", "Change amount is too large."))?;
        let label = method_label(draft.method, false);
        if !methods_seen.contains(&label) {
            methods_seen.push(label);
        }
        items.push(json!({
            "line_number": idx + 1,
            "method": draft.method,
            "tendered_amount": tendered.to_string(),
            "amount": amount.to_string(),
            "change_amount": change.to_string(),
            "reference": draft.reference,
        }));
    }

    if paid_total < order_total {
        let short = bilibi_locale::money(order_total - paid_total, places.get());
        return Err(bilibi_agent_api::invalid(
            "tenders",
            format!("Payment is short by {short} {currency_code}."),
        ));
    }
    if paid_total > order_total {
        let total_shown = bilibi_locale::money(order_total, places.get());
        return Err(bilibi_agent_api::invalid(
            "tenders",
            format!("Applied payment exceeds the sale total of {total_shown} {currency_code}."),
        ));
    }

    let tendered_total = places
        .check(tendered_total)
        .map_err(|_| bilibi_database::Error::Internal)?;
    let paid_total = places
        .check(paid_total)
        .map_err(|_| bilibi_database::Error::Internal)?;
    let change_due = places
        .check(change_due)
        .map_err(|_| bilibi_database::Error::Internal)?;

    Ok(Some(ResolvedTenders {
        items,
        tendered_total,
        paid_total,
        change_due,
        summary: methods_seen.join(" + "),
    }))
}

/// Stamp counter-sale markers and resolved payment tenders onto initial draft
/// `facts` before order confirmation freezes `facts`.
pub(crate) fn stamp_facts(v: &Value, facts: &mut Value) {
    facts["counter_sale"] = json!(true);
    if let Some(resolved) = v.get("_resolved_tenders") {
        facts["tenders"] = resolved.get("items").cloned().unwrap_or_else(|| json!([]));
        facts["tendered_total"] = resolved
            .get("tendered_total")
            .cloned()
            .unwrap_or(Value::Null);
        facts["paid_total"] = resolved.get("paid_total").cloned().unwrap_or(Value::Null);
        facts["change_due"] = resolved.get("change_due").cloned().unwrap_or(Value::Null);
        facts["payment_summary"] = resolved.get("summary").cloned().unwrap_or(Value::Null);
    }
}
