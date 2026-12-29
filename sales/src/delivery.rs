//! Delivery quantities are reserved from draft onward. All callers hold the
//! company write lock before preparing a delivery or changing its source order.
use crate::{
    delivery_lots::{
        apply_lots_to_line, validate_delivery_facts_publishable,
        validate_preview_line_lots_publishable, MAX_MEMBERS,
    },
    prepare::{decimal, integer, required, text, Prepared},
    store, Record,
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

pub(crate) async fn has_active(
    c: &dyn OperationClient,
    s: &Scope,
    co: i64,
    order: i64,
) -> Result<bool> {
    Ok(c.query_opt("SELECT id FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='delivery' AND (facts->>'order_id')::bigint=$3 AND status<>'cancelled' LIMIT 1", &[&s.tenant(), &co, &order]).await?.is_some())
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct LineDeliveryQty {
    pub(crate) reserved: Decimal,
    pub(crate) shipped: Decimal,
    pub(crate) delivered: Decimal,
}

pub(crate) async fn quantities(
    c: &dyn OperationClient,
    s: &Scope,
    co: i64,
    order: i64,
) -> Result<BTreeMap<i64, LineDeliveryQty>> {
    let mut by_order = quantities_for(c, s, co, &[order]).await?;
    Ok(by_order.remove(&order).unwrap_or_default())
}

async fn quantities_for(
    c: &dyn OperationClient,
    s: &Scope,
    co: i64,
    orders: &[i64],
) -> Result<BTreeMap<i64, BTreeMap<i64, LineDeliveryQty>>> {
    let rows = c.query(
        "SELECT (line->>'order_line_number')::bigint, sum((line->>'quantity')::numeric)::text,
                COALESCE(sum((line->>'quantity')::numeric) FILTER (WHERE status='shipped'),0)::text,
                COALESCE(sum((line->>'quantity')::numeric) FILTER (WHERE status IN ('delivered','finished')),0)::text,
                (facts->>'order_id')::bigint
         FROM commerce_sales_documents CROSS JOIN LATERAL jsonb_array_elements(facts->'lines') line
         WHERE tenant_id=$1 AND company_id=$2 AND kind='delivery'
           AND (facts->>'order_id')::bigint=ANY($3) AND status<>'cancelled' GROUP BY 5,1",
        &[&s.tenant(), &co, &orders]).await?;
    let mut by_order = BTreeMap::new();
    for r in rows {
        let reserved = Decimal::from_str(
            &r.try_get::<_, String>(1)
                .map_err(bilibi_database::Error::from)?,
        )
        .map_err(|_| bilibi_database::Error::Internal)?;
        let shipped = Decimal::from_str(
            &r.try_get::<_, String>(2)
                .map_err(bilibi_database::Error::from)?,
        )
        .map_err(|_| bilibi_database::Error::Internal)?;
        let delivered = Decimal::from_str(
            &r.try_get::<_, String>(3)
                .map_err(bilibi_database::Error::from)?,
        )
        .map_err(|_| bilibi_database::Error::Internal)?;
        let order: i64 = r.try_get(4).map_err(bilibi_database::Error::from)?;
        by_order.entry(order).or_insert_with(BTreeMap::new).insert(
            r.try_get(0).map_err(bilibi_database::Error::from)?,
            LineDeliveryQty {
                reserved,
                shipped,
                delivered,
            },
        );
    }
    Ok(by_order)
}

pub(crate) async fn list_progress(
    c: &dyn OperationClient,
    s: &Scope,
    orders: &mut [Record],
) -> bilibi_database::Result<()> {
    let mut companies = BTreeMap::new();
    for order in orders.iter_mut().filter(|r| r.status == "confirmed") {
        companies
            .entry(order.company_id)
            .or_insert_with(Vec::new)
            .push(order);
    }
    for (company, rows) in companies {
        let ids: Vec<_> = rows.iter().map(|r| r.id).collect();
        let mut used = quantities_for(c, s, company, &ids)
            .await
            .map_err(|_| bilibi_database::Error::Internal)?;
        for order in rows {
            apply_progress(order, &used.remove(&order.id).unwrap_or_default())?;
        }
    }
    Ok(())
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
    apply_progress(order, &used)
}

fn apply_progress(
    order: &mut Record,
    used: &BTreeMap<i64, LineDeliveryQty>,
) -> bilibi_database::Result<()> {
    if let Some(lines) = order.facts["lines"].as_array_mut() {
        for line in lines {
            let number = line["line_number"]
                .as_i64()
                .ok_or(bilibi_database::Error::Internal)?;
            let quantity = Decimal::from_str(text(line, "quantity"))
                .map_err(|_| bilibi_database::Error::Internal)?;
            let qty = used.get(&number).copied().unwrap_or_default();
            line["shipped"] = json!(qty.shipped.to_string());
            line["delivered"] = json!(qty.delivered.to_string());
            line["remaining"] = json!((quantity - qty.delivered).to_string());
            line["available"] = json!((quantity - qty.reserved).to_string());
        }
    }
    Ok(())
}
fn validate_lot_code(raw: &str, label: &str) -> Result<String> {
    let trimmed = raw.trim();
    if !crate::delivery_lots::valid_lot_code(trimmed) {
        return Err(bilibi_agent_api::invalid(
            "lines",
            format!("{label}: enter a lot code up to 255 characters."),
        ));
    }
    Ok(trimmed.to_owned())
}

fn parse_line_lots(
    request: &Value,
    line_quantity: Decimal,
    label: &str,
) -> Result<Vec<(String, Decimal)>> {
    let single = match request.get("lot_code") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) if s.trim().is_empty() => None,
        Some(Value::String(s)) => Some(validate_lot_code(s, label)?),
        Some(_) => {
            return Err(bilibi_agent_api::invalid(
                "lines",
                format!("{label}: enter a lot code as text."),
            ));
        }
    };
    let array = match request.get("lots") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) => Some(items),
        Some(_) => {
            return Err(bilibi_agent_api::invalid(
                "lines",
                format!("{label}: supply lots as a list of lot allocations."),
            ));
        }
    };
    if single.is_some() && array.is_some_and(|items| !items.is_empty()) {
        return Err(bilibi_agent_api::invalid(
            "lines",
            format!("{label}: pass either lot_code or lots on a line, not both."),
        ));
    }
    if let Some(code) = single {
        return Ok(vec![(code, line_quantity.normalize())]);
    }
    let Some(items) = array.filter(|items| !items.is_empty()) else {
        return Ok(Vec::new());
    };
    if items.len() > MAX_MEMBERS {
        return Err(bilibi_agent_api::invalid(
            "lines",
            format!(
                "{label}: allocate at most {MAX_MEMBERS} lots per delivery line; split larger shipments across another delivery order."
            ),
        ));
    }
    let mut seen = BTreeSet::new();
    let mut parsed = Vec::with_capacity(items.len());
    let mut sum = Decimal::ZERO;
    for item in items {
        let raw_code = item
            .get("lot_code")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| {
                bilibi_agent_api::invalid(
                    "lines",
                    format!("{label}: enter a lot code for every lot allocation."),
                )
            })?;
        let code = validate_lot_code(raw_code, label)?;
        if !seen.insert(code.clone()) {
            return Err(bilibi_agent_api::invalid(
                "lines",
                format!("{label}: list lot {code} only once."),
            ));
        }
        let qty = decimal(item, "quantity", true).map_err(|_| {
            bilibi_agent_api::invalid(
                "lines",
                format!("{label}: enter a positive quantity for lot {code}."),
            )
        })?;
        sum += qty;
        parsed.push((code, qty.normalize()));
    }
    if sum > line_quantity {
        return Err(bilibi_agent_api::invalid(
            "lines",
            format!(
                "{label}: lot quantities ({}) cannot exceed the delivery quantity ({}).",
                sum.normalize(),
                line_quantity.normalize()
            ),
        ));
    }
    Ok(parsed)
}

pub(crate) fn validate_request_lots(company: i64, v: &Value) -> Result<()> {
    let Some(selected) = v.get("lines").and_then(Value::as_array) else {
        return Ok(());
    };
    let reference = text(v, "reference");
    let part_count = selected.len().max(1);
    for (idx, request) in selected.iter().enumerate() {
        let n = integer(request, "order_line_number")?;
        let quantity = decimal(request, "quantity", true)?;
        let label = format!("Order line {n}");
        let lots = parse_line_lots(request, quantity, &label)?;
        validate_preview_line_lots_publishable(
            company,
            reference,
            idx + 1,
            part_count,
            (idx + 1) as i64,
            n,
            quantity,
            &lots,
            &label,
        )?;
    }
    Ok(())
}

pub(crate) fn validate_update_shape(
    company: i64,
    v: &Value,
    known_lines: Option<&[(i64, i64, Decimal)]>,
) -> Result<()> {
    let patches = v
        .get("lines")
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty() && a.len() <= MAX_MEMBERS)
        .ok_or_else(|| {
            bilibi_agent_api::invalid("lines", "Choose between 1 and 100 delivery lines.")
        })?;
    let part_count = known_lines.map_or(patches.len(), |k| k.len()).max(1);
    let mut touched = BTreeSet::new();
    let mut seen_line = BTreeSet::new();
    let mut seen_order_line = BTreeSet::new();
    for (idx, patch) in patches.iter().enumerate() {
        let has_ln = patch.get("line_number").is_some_and(|x| !x.is_null());
        let has_oln = patch.get("order_line_number").is_some_and(|x| !x.is_null());
        if !has_ln && !has_oln {
            return Err(bilibi_agent_api::invalid(
                "lines",
                "Specify line_number or order_line_number for each delivery line.",
            ));
        }
        let wanted_ln = if has_ln {
            Some(integer(patch, "line_number")?)
        } else {
            None
        };
        let wanted_oln = if has_oln {
            Some(integer(patch, "order_line_number")?)
        } else {
            None
        };
        let (line_no, order_line_no, line_qty, label) = if let Some(known) = known_lines {
            let pos = known
                .iter()
                .position(|(ln, oln, _)| {
                    wanted_ln.is_none_or(|w| *ln == w) && wanted_oln.is_none_or(|w| *oln == w)
                })
                .ok_or_else(|| {
                    bilibi_agent_api::invalid("lines", "Choose a line from this delivery order.")
                })?;
            if !touched.insert(pos) {
                return Err(bilibi_agent_api::invalid(
                    "lines",
                    "List each delivery line only once.",
                ));
            }
            let (ln, oln, qty) = known[pos];
            (ln, oln, qty, format!("Line {ln}"))
        } else if let Some(ln) = wanted_ln {
            if !seen_line.insert(ln) {
                return Err(bilibi_agent_api::invalid(
                    "lines",
                    "List each delivery line only once.",
                ));
            }
            (
                ln,
                wanted_oln.unwrap_or(ln),
                Decimal::from(999_999_999),
                format!("Line {ln}"),
            )
        } else {
            let oln = wanted_oln.unwrap_or(1);
            if !seen_order_line.insert(oln) {
                return Err(bilibi_agent_api::invalid(
                    "lines",
                    "List each delivery line only once.",
                ));
            }
            (
                (idx + 1) as i64,
                oln,
                Decimal::from(999_999_999),
                format!("Order line {oln}"),
            )
        };
        if known_lines.is_some() && patch.get("quantity").is_some_and(|q| !q.is_null()) {
            let req_qty = decimal(patch, "quantity", true)?;
            if req_qty.normalize() != line_qty.normalize() {
                return Err(bilibi_agent_api::invalid(
                    "lines",
                    "Delivery quantities cannot be changed. Cancel and replace the delivery order to change quantities.",
                ));
            }
        }
        let lots = parse_line_lots(patch, line_qty, &label)?;
        validate_preview_line_lots_publishable(
            company,
            "",
            idx + 1,
            part_count,
            line_no,
            order_line_no,
            line_qty,
            &lots,
            &label,
        )?;
    }
    Ok(())
}

pub(crate) async fn prepare(
    action: &str,
    c: &dyn OperationClient,
    s: &Scope,
    v: &Value,
    mut p: Prepared,
    parties: &PartyProofs,
    tx: Option<&MutationTransaction<'_>>,
) -> Result<Prepared> {
    if let Some(old) = p.old.clone() {
        if crate::external::is_marked(&old) {
            return Err(crate::external::master("status"));
        }
        let order = store::get(
            c,
            s.tenant(),
            p.company,
            "order",
            integer(&old.facts, "order_id")?,
        )
        .await?;
        if order.as_ref().is_some_and(crate::external::is_marked) {
            return Err(crate::external::master("status"));
        }
        if action == "delivery.update" {
            crate::delivery_lots::require_draft(&old.status)?;
            crate::external::refuse_fields(v, "delivery.update")?;
            let patches = v
                .get("lines")
                .and_then(Value::as_array)
                .filter(|a| !a.is_empty() && a.len() <= 100)
                .ok_or_else(|| {
                    bilibi_agent_api::invalid("lines", "Choose between 1 and 100 delivery lines.")
                })?;
            let lines = p.facts["lines"]
                .as_array_mut()
                .ok_or(bilibi_database::Error::Internal)?;
            let mut touched = BTreeSet::new();
            for patch in patches {
                let has_ln = patch.get("line_number").is_some_and(|x| !x.is_null());
                let has_oln = patch.get("order_line_number").is_some_and(|x| !x.is_null());
                if !has_ln && !has_oln {
                    return Err(bilibi_agent_api::invalid(
                        "lines",
                        "Specify line_number or order_line_number for each delivery line.",
                    ));
                }
                let wanted_ln = if has_ln {
                    Some(integer(patch, "line_number")?)
                } else {
                    None
                };
                let wanted_oln = if has_oln {
                    Some(integer(patch, "order_line_number")?)
                } else {
                    None
                };
                let idx = lines
                    .iter()
                    .position(|line| {
                        wanted_ln.is_none_or(|ln| line["line_number"].as_i64() == Some(ln))
                            && wanted_oln
                                .is_none_or(|oln| line["order_line_number"].as_i64() == Some(oln))
                    })
                    .ok_or_else(|| {
                        bilibi_agent_api::invalid(
                            "lines",
                            "Choose a line from this delivery order.",
                        )
                    })?;
                if !touched.insert(idx) {
                    return Err(bilibi_agent_api::invalid(
                        "lines",
                        "List each delivery line only once.",
                    ));
                }
                let line_no = lines[idx]["line_number"]
                    .as_i64()
                    .unwrap_or((idx + 1) as i64);
                let line_qty = Decimal::from_str(text(&lines[idx], "quantity"))
                    .map_err(|_| bilibi_database::Error::Internal)?;
                if patch.get("quantity").is_some_and(|q| !q.is_null()) {
                    let req_qty = decimal(patch, "quantity", true)?;
                    if req_qty.normalize() != line_qty.normalize() {
                        return Err(bilibi_agent_api::invalid(
                            "lines",
                            "Draft delivery quantities cannot be changed. Cancel and replace the draft to change quantities.",
                        ));
                    }
                }
                let lots = parse_line_lots(patch, line_qty, &format!("Line {line_no}"))?;
                apply_lots_to_line(&mut lines[idx], &lots, line_qty);
            }
            validate_delivery_facts_publishable(p.company, Some(&old), &p.facts)?;
            p.target = old.status.clone();
            return Ok(p);
        }
        let to = required(v, "status", 20)?;
        crate::transitions::check_delivery(&old.status, &to)?;
        if to != "cancelled" {
            confirmed_order(c, s, p.company, integer(&old.facts, "order_id")?).await?;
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
        c.query_opt("SELECT id FROM commerce_sales_documents WHERE tenant_id=$1 AND company_id=$2 AND kind='order' AND number=$3", &[&s.tenant(),&p.company,&number]).await?.ok_or(Error::NotFound)?.try_get(0).map_err(bilibi_database::Error::from)?
    };
    let order = confirmed_order(c, s, p.company, order_id).await?;
    let used = quantities(c, s, p.company, order_id).await?;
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
                let q = Decimal::from_str(text(l, "quantity")).ok()?
                    - used.get(&n).copied().unwrap_or_default().reserved;
                (q > Decimal::ZERO).then(|| json!({"order_line_number":n,"quantity":q.to_string()}))
            })
            .collect()
    };
    if requests.is_empty() {
        return Err(bilibi_agent_api::invalid(
            "lines",
            "This order has no quantities available for delivery.",
        ));
    }
    let mut seen = BTreeSet::new();
    let mut lines = Vec::new();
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
        let ordered = Decimal::from_str(text(original, "quantity"))
            .map_err(|_| bilibi_database::Error::Internal)?;
        let available = ordered - used.get(&n).copied().unwrap_or_default().reserved;
        if quantity > available {
            return Err(bilibi_agent_api::invalid(
                "lines",
                format!("Order line {n} has {available} available for delivery."),
            ));
        }
        let lots = parse_line_lots(&request, quantity, &format!("Order line {n}"))?;
        let mut line = json!({
            "line_number": lines.len() + 1,
            "order_line_number": n,
            "product_id": original["product_id"],
            "product_code": original["product_code"],
            "description": original["description"],
            "unit": original["unit"],
            "ordered_quantity": original["quantity"],
            "quantity": quantity.to_string(),
        });
        apply_lots_to_line(&mut line, &lots, quantity);
        lines.push(line);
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
    let packing_chunk_val = v.get("packing_chunk").filter(|x| !x.is_null());
    let packing_ref = match (
        v.get("packing_list_id").filter(|x| !x.is_null()),
        v.get("packing_number").filter(|x| !x.is_null()),
    ) {
        (None, None) => {
            if packing_chunk_val.is_some() {
                return Err(bilibi_agent_api::invalid(
                    "packing_list_id",
                    "Packing list references are recorded automatically from warehouse packing.",
                ));
            }
            None
        }
        (Some(_), None) | (None, Some(_)) => {
            return Err(bilibi_agent_api::invalid(
                "packing_list_id",
                "Supply both packing list ID and packing number.",
            ));
        }
        (Some(_), Some(_)) => {
            if s.principal() != Some(crate::packing_subscriber::PACKING_PRINCIPAL) {
                return Err(bilibi_agent_api::invalid(
                    "packing_list_id",
                    "Packing list references are recorded automatically from warehouse packing.",
                ));
            }
            let pl_id = integer(v, "packing_list_id")?;
            let pl_num = required(v, "packing_number", 64)?;
            let pl_chunk = if packing_chunk_val.is_some() {
                let raw = integer(v, "packing_chunk")?;
                i32::try_from(raw).map_err(|_| {
                    bilibi_agent_api::invalid("packing_chunk", "Enter a positive chunk index.")
                })?
            } else {
                1
            };
            let exists = c
                .query_opt(
                    "SELECT id FROM commerce_sales_documents \
                     WHERE tenant_id=$1 AND company_id=$2 AND kind='delivery' \
                       AND facts->>'packing_list_id' IS NOT NULL \
                       AND (facts->>'packing_list_id')::bigint=$3 \
                       AND COALESCE((facts->>'packing_chunk')::integer, 1)=$4 \
                     LIMIT 1",
                    &[&s.tenant(), &p.company, &pl_id, &pl_chunk],
                )
                .await?
                .is_some();
            if exists {
                return Err(bilibi_database::Error::Conflict.into());
            }
            Some((pl_id, pl_num, pl_chunk))
        }
    };
    let recipient = parties.party_identity(c, s, customer).await?;
    let sql = match tx {
        Some(tx) => tx.sql(),
        None => c.transaction().ok_or(bilibi_database::Error::Internal)?,
    };
    let issuer = bilibi_company::identity(sql, s, p.company)
        .await?
        .ok_or(Error::NotFound)?;
    let ship_to = text(v, "ship_to");
    if !ship_to.is_empty() {
        required(v, "ship_to", 1600)?;
    }
    let mut facts = json!({
        "order_id":order.id,"order_number":order.code,"order_revision":order.revision,
        "customer_kind":order.facts["customer_kind"],"customer_id":customer_id,
        "customer_code":order.facts["customer_code"],"customer_name":recipient.name,
        "issuer_name":issuer.display_name,
        "ship_to":ship_to,"reference":text(v,"reference"),"lines":lines,
    });
    if let Some((pl_id, pl_num, pl_chunk)) = packing_ref {
        facts["packing_list_id"] = json!(pl_id);
        facts["packing_number"] = json!(pl_num);
        if pl_chunk > 1 {
            facts["packing_chunk"] = json!(pl_chunk);
        }
    }
    if text(v, "reference").chars().count() > 200 {
        return Err(bilibi_agent_api::invalid(
            "reference",
            "Use up to 200 characters.",
        ));
    }
    validate_delivery_facts_publishable(p.company, None, &facts)?;
    p.facts = facts;
    crate::external::apply_create(v, "delivery", crate::external::is_marked(&order), &mut p)?;
    Ok(p)
}
async fn confirmed_order(c: &dyn OperationClient, s: &Scope, co: i64, id: i64) -> Result<Record> {
    let order = store::get(c, s.tenant(), co, "order", id)
        .await?
        .ok_or(Error::NotFound)?;
    if order.status != "confirmed" {
        return Err(bilibi_agent_api::invalid(
            "order_id",
            "Choose a confirmed sales order.",
        ));
    }
    Ok(order)
}
