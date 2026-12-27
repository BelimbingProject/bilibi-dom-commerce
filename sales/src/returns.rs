//! Sales return orders against delivered sales order quantities.
//! Return quantities reserve from draft onward under the company write lock.
use crate::{
    prepare::{decimal, integer, money, required, text, Prepared},
    store, Record, CONFIRM,
};
use bilibi_agent_api::{Error, OperationClient, Result};
use bilibi_database::MutationTransaction;
use bilibi_party_ids::{OrganisationId, PartyId, PersonId};
use bilibi_tenancy::{PartyProofs, Scope};
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    str::FromStr,
};

pub(crate) async fn quantities(
    c: &dyn OperationClient,
    s: &Scope,
    co: i64,
    order: i64,
) -> Result<BTreeMap<i64, (Decimal, Decimal)>> {
    let rows = c
        .query(
            "SELECT (line->>'order_line_number')::bigint, \
                    sum((line->>'quantity')::numeric)::text, \
                    COALESCE(sum((line->>'quantity')::numeric) FILTER (WHERE status='received'),0)::text \
             FROM commerce_sales_documents \
             CROSS JOIN LATERAL jsonb_array_elements(facts->'lines') line \
             WHERE tenant_id=$1 AND company_id=$2 AND kind='return' AND (facts->>'order_id')::bigint=$3 AND status<>'cancelled' \
             GROUP BY 1",
            &[&s.tenant(), &co, &order],
        )
        .await?;
    rows.iter()
        .map(|r| {
            let reserved = Decimal::from_str(
                &r.try_get::<_, String>(1)
                    .map_err(bilibi_database::Error::from)?,
            )
            .map_err(|_| bilibi_database::Error::Internal)?;
            let received = Decimal::from_str(
                &r.try_get::<_, String>(2)
                    .map_err(bilibi_database::Error::from)?,
            )
            .map_err(|_| bilibi_database::Error::Internal)?;
            Ok((
                r.try_get(0).map_err(bilibi_database::Error::from)?,
                (reserved, received),
            ))
        })
        .collect()
}

pub(crate) async fn reserved_amounts(
    c: &dyn OperationClient,
    s: &Scope,
    co: i64,
    order: i64,
) -> Result<BTreeMap<i64, (Decimal, Decimal)>> {
    let rows = c
        .query(
            "SELECT (line->>'order_line_number')::bigint, \
                    COALESCE(sum((line->>'subtotal')::numeric), 0)::text, \
                    COALESCE(sum((line->>'tax_total')::numeric), 0)::text \
             FROM commerce_sales_documents \
             CROSS JOIN LATERAL jsonb_array_elements(facts->'lines') line \
             WHERE tenant_id=$1 AND company_id=$2 AND kind='return' AND (facts->>'order_id')::bigint=$3 AND status<>'cancelled' \
             GROUP BY 1",
            &[&s.tenant(), &co, &order],
        )
        .await?;
    rows.iter()
        .map(|r| {
            let sub = Decimal::from_str(
                &r.try_get::<_, String>(1)
                    .map_err(bilibi_database::Error::from)?,
            )
            .map_err(|_| bilibi_database::Error::Internal)?;
            let tax = Decimal::from_str(
                &r.try_get::<_, String>(2)
                    .map_err(bilibi_database::Error::from)?,
            )
            .map_err(|_| bilibi_database::Error::Internal)?;
            Ok((
                r.try_get(0).map_err(bilibi_database::Error::from)?,
                (sub, tax),
            ))
        })
        .collect()
}

pub(crate) async fn progress(
    c: &dyn OperationClient,
    s: &Scope,
    co: i64,
    order: &mut Record,
) -> bilibi_database::Result<()> {
    let used = quantities(c, s, co, order.id)
        .await
        .map_err(|_| bilibi_database::Error::Internal)?;
    if let Some(lines) = order.facts["lines"].as_array_mut() {
        for line in lines {
            let number = line["line_number"]
                .as_i64()
                .ok_or(bilibi_database::Error::Internal)?;
            let delivered = Decimal::from_str(text(line, "delivered"))
                .map_err(|_| bilibi_database::Error::Internal)?;
            let (reserved, received) = used.get(&number).copied().unwrap_or_default();
            let returnable = (delivered - reserved).max(Decimal::ZERO);
            line["returned"] = json!(received.to_string());
            line["returnable"] = json!(returnable.to_string());
        }
    }
    Ok(())
}

pub(crate) async fn prepare(
    c: &dyn OperationClient,
    s: &Scope,
    v: &Value,
    mut p: Prepared,
    parties: &PartyProofs,
    currencies: &bilibi_currency::Currencies,
    tx: Option<&MutationTransaction<'_>>,
) -> Result<Prepared> {
    if let Some(old) = &p.old {
        let to = required(v, "status", 20)?;
        crate::transitions::check_return(&old.status, &to)?;
        if to == "received" {
            let order_id = integer(&old.facts, "order_id")?;
            let order = authorized_order(c, s, p.company, order_id).await?;
            if crate::external::is_marked(&order) {
                return Err(crate::external::master("status"));
            }
            let delivered = crate::delivery::quantities(c, s, p.company, order_id).await?;
            let returned = quantities(c, s, p.company, order_id).await?;
            let lines = old.facts["lines"]
                .as_array()
                .ok_or(bilibi_database::Error::Internal)?;
            for line in lines {
                let n = integer(line, "order_line_number")?;
                let qty = Decimal::from_str(text(line, "quantity"))
                    .map_err(|_| bilibi_database::Error::Internal)?;
                let del_qty = delivered.get(&n).copied().unwrap_or_default().delivered;
                let res_qty = returned.get(&n).copied().unwrap_or_default().0;
                if del_qty < res_qty || del_qty < qty {
                    return Err(bilibi_agent_api::invalid(
                        "status",
                        format!("Order line {n} does not have enough delivered quantity to receive this return."),
                    ));
                }
            }
        }
        p.reason = if to == "cancelled" {
            required(v, "reason", 500)?
        } else {
            text(v, "reason").to_owned()
        };
        if p.reason.chars().count() > 500 {
            return Err(bilibi_agent_api::invalid(
                "reason",
                "Use up to 500 characters.",
            ));
        }
        p.target = to;
        return Ok(p);
    }

    let order_id = if v["order_id"].as_i64().is_some() {
        if v["order_number"].as_i64().is_some() {
            return Err(bilibi_agent_api::invalid(
                "order_id",
                "Choose an order by its ID or its number, not both.",
            ));
        }
        integer(v, "order_id")?
    } else {
        let number = integer(v, "order_number")?;
        c.query_opt(
            "SELECT id FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='order' AND number=$3",
            &[&s.tenant(), &p.company, &number],
        )
        .await?
        .ok_or(Error::NotFound)?
        .try_get(0)
        .map_err(bilibi_database::Error::from)?
    };
    let order = authorized_order(c, s, p.company, order_id).await?;
    if crate::external::is_marked(&order) {
        return Err(crate::external::master("order_id"));
    }
    let delivered = crate::delivery::quantities(c, s, p.company, order_id).await?;
    let returned = quantities(c, s, p.company, order_id).await?;
    let taken_amounts = reserved_amounts(c, s, p.company, order_id).await?;
    let source = order.facts["lines"]
        .as_array()
        .ok_or(bilibi_database::Error::Internal)?;
    let selected = v.get("lines").filter(|v| !v.is_null());
    let requests = if let Some(lines) = selected {
        lines
            .as_array()
            .filter(|a| !a.is_empty() && a.len() <= 100)
            .ok_or_else(|| {
                bilibi_agent_api::invalid("lines", "Choose between 1 and 100 order lines.")
            })?
            .clone()
    } else {
        source
            .iter()
            .filter_map(|l| {
                let n = l["line_number"].as_i64()?;
                let del_qty = delivered.get(&n).copied().unwrap_or_default().delivered;
                let ret_qty = returned.get(&n).copied().unwrap_or_default().0;
                let q = del_qty - ret_qty;
                (q > Decimal::ZERO)
                    .then(|| json!({"order_line_number": n, "quantity": q.to_string()}))
            })
            .collect()
    };
    if requests.is_empty() {
        return Err(bilibi_agent_api::invalid(
            "lines",
            "This order has no delivered quantities available to return.",
        ));
    }

    let sql = match tx {
        Some(tx) => tx.sql(),
        None => c.transaction().ok_or(bilibi_database::Error::Internal)?,
    };
    let curr_code = text(&order.facts, "currency_code");
    let currency = currencies
        .get(sql, s, curr_code)
        .await?
        .ok_or(bilibi_database::Error::Internal)?;
    let places = currency.minor_units;

    let mut seen = BTreeSet::new();
    let mut lines = Vec::new();
    let mut subtotal = Decimal::ZERO;
    let mut tax_total = Decimal::ZERO;
    for request in requests {
        let n = integer(&request, "order_line_number")?;
        if !seen.insert(n) {
            return Err(bilibi_agent_api::invalid(
                "lines",
                "Choose each order line only once.",
            ));
        }
        let original = source
            .iter()
            .find(|l| l["line_number"].as_i64() == Some(n))
            .ok_or_else(|| {
                bilibi_agent_api::invalid("lines", "Choose a line from this sales order.")
            })?;
        let quantity = decimal(&request, "quantity", true)?;
        let del_qty = delivered.get(&n).copied().unwrap_or_default().delivered;
        let ret_qty = returned.get(&n).copied().unwrap_or_default().0;
        let available = del_qty - ret_qty;
        if quantity > available {
            return Err(bilibi_agent_api::invalid(
                "lines",
                format!("Order line {n} has {available} delivered and available to return."),
            ));
        }
        let unit_price = Decimal::from_str(text(original, "unit_price"))
            .map_err(|_| bilibi_database::Error::Internal)?;
        let rate = Decimal::from_str(text(original, "tax_rate"))
            .map_err(|_| bilibi_database::Error::Internal)?;
        let ordered_qty = Decimal::from_str(text(original, "quantity"))
            .map_err(|_| bilibi_database::Error::Internal)?;
        let whole_net = Decimal::from_str(text(original, "subtotal"))
            .map_err(|_| bilibi_database::Error::Internal)?;
        let whole_tax = Decimal::from_str(text(original, "tax_total"))
            .map_err(|_| bilibi_database::Error::Internal)?;
        let incl = original
            .get("price_includes_tax")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let (taken_net, taken_tax) = taken_amounts.get(&n).copied().unwrap_or_default();
        let (net, tax) = if ordered_qty > Decimal::ZERO {
            let share = bilibi_currency::Share {
                done: ret_qty + quantity,
                of: ordered_qty,
            };
            let net = currency
                .places()
                .rest(whole_net, taken_net, share)
                .ok_or_else(|| {
                    bilibi_agent_api::invalid("lines", "The line amount is too large.")
                })?;
            let tax = currency
                .places()
                .rest(whole_tax, taken_tax, share)
                .ok_or_else(|| bilibi_agent_api::invalid("lines", "The line tax is too large."))?;
            (net, tax)
        } else {
            crate::line::amounts(currency.places(), quantity, unit_price, rate, incl)?
        };
        subtotal += net;
        tax_total += tax;
        lines.push(json!({
            "line_number": lines.len() + 1,
            "order_line_number": n,
            "product_id": original["product_id"],
            "product_code": original["product_code"],
            "description": original["description"],
            "unit": original["unit"],
            "ordered_quantity": original["quantity"],
            "delivered_quantity": del_qty.to_string(),
            "quantity": quantity.to_string(),
            "unit_price": unit_price.to_string(),
            "price_includes_tax": incl,
            "tax_code": original["tax_code"],
            "tax_rate": rate.to_string(),
            "subtotal": net.to_string(),
            "tax_total": tax.to_string(),
            "total": (net + tax).to_string(),
        }));
    }

    let customer_id = integer(&order.facts, "customer_id")?;
    let customer = match text(&order.facts, "customer_kind") {
        "company" => PartyId::Organisation(
            OrganisationId::new(customer_id).map_err(|_| bilibi_database::Error::Internal)?,
        ),
        "person" => PartyId::Person(
            PersonId::new(customer_id).map_err(|_| bilibi_database::Error::Internal)?,
        ),
        _ => return Err(bilibi_database::Error::Internal.into()),
    };
    let recipient = parties.party_identity(c, s, customer).await?;
    let reference = text(v, "reference");
    if reference.chars().count() > 200 {
        return Err(bilibi_agent_api::invalid(
            "reference",
            "Use up to 200 characters.",
        ));
    }
    let reason = text(v, "reason");
    if reason.chars().count() > 500 {
        return Err(bilibi_agent_api::invalid(
            "reason",
            "Use up to 500 characters.",
        ));
    }
    p.facts = json!({
        "order_id": order.id,
        "order_number": order.code,
        "order_revision": order.revision,
        "customer_kind": order.facts["customer_kind"],
        "customer_id": customer_id,
        "customer_code": order.facts["customer_code"],
        "customer_name": recipient.name,
        "currency_code": currency.code,
        "incoterm_code": order.facts["incoterm_code"],
        "payment_term_code": order.facts["payment_term_code"],
        "payment_term_rule_kind": order.facts["payment_term_rule_kind"],
        "payment_term_net_days": order.facts["payment_term_net_days"],
        "reference": reference,
        "reason": reason,
        "lines": lines,
        "subtotal": money(subtotal, places).to_string(),
        "tax_total": money(tax_total, places).to_string(),
        "total": money(subtotal + tax_total, places).to_string(),
    });
    Ok(p)
}

/// The order a return is for, once the caller may return it.
pub(crate) async fn source_order(
    c: &dyn OperationClient,
    s: &Scope,
    co: i64,
    id: i64,
) -> Result<Record> {
    let order = store::get(c, s.tenant(), co, "order", id)
        .await?
        .ok_or(Error::NotFound)?;
    if order.is_counter_order() {
        crate::authorize(c, s, co, CONFIRM).await?;
    }
    Ok(order)
}

async fn authorized_order(c: &dyn OperationClient, s: &Scope, co: i64, id: i64) -> Result<Record> {
    let order = source_order(c, s, co, id).await?;
    if order.status != "confirmed" {
        return Err(bilibi_agent_api::invalid(
            "order_id",
            "Choose a confirmed sales order.",
        ));
    }
    Ok(order)
}
