//! Base Events / Queue payload bounds and oversized packing-list chunking for
//! delivery lot allocations.
use crate::{prepare::text, Record};
use bilibi_agent_api::Result;
use rust_decimal::Decimal;
use serde_json::{json, Value};

pub(crate) const MAX_DEPTH: usize = 8;
pub(crate) const MAX_MEMBERS: usize = 100;
pub(crate) const MAX_KEY_BYTES: usize = 128;
pub(crate) const MAX_STRING_BYTES: usize = 16_384;
pub(crate) const MAX_ENCODED_BYTES: usize = 65_536;

const WORST_ID: i64 = i64::MAX;
const WORST_NUMBER: &str = "9223372036854775807";

pub(crate) fn require_draft(status: &str) -> Result<()> {
    if status != "draft" {
        return Err(bilibi_agent_api::invalid(
            "status",
            "Change lots while the delivery order is still a draft.",
        ));
    }
    Ok(())
}

pub(crate) fn can_edit_lots(record: &Record) -> bool {
    record.status == "draft" && !crate::external::is_marked(record)
}

/// Packing and delivery identify stock by the entire code. Never shorten it
/// to fit a display field, since distinct lots can share a prefix.
pub(crate) fn valid_lot_code(code: &str) -> bool {
    (1..=255).contains(&code.chars().count()) && !code.chars().any(char::is_control)
}

pub(crate) struct PackedOrderLine<'a> {
    pub(crate) order_line_number: i64,
    pub(crate) original: &'a Value,
    pub(crate) total_quantity: Decimal,
    pub(crate) lots: Vec<(String, Decimal)>,
}

pub(crate) fn apply_lots_to_line(
    line: &mut Value,
    lots: &[(String, Decimal)],
    line_quantity: Decimal,
) {
    let Some(obj) = line.as_object_mut() else {
        return;
    };
    obj.remove("lot_code");
    obj.remove("lots");
    if lots.is_empty() {
        return;
    }
    obj.insert(
        "lots".into(),
        Value::Array(
            lots.iter()
                .map(|(code, qty)| {
                    json!({
                        "lot_code": code,
                        "quantity": qty.normalize().to_string(),
                    })
                })
                .collect(),
        ),
    );
    if lots.len() == 1 && lots[0].1.normalize() == line_quantity.normalize() {
        obj.insert("lot_code".into(), json!(lots[0].0));
    }
}

fn walk_queue_bounds(value: &Value, depth: usize) -> bool {
    if depth > MAX_DEPTH {
        return false;
    }
    match value {
        Value::String(s) => s.len() <= MAX_STRING_BYTES,
        Value::Array(items) => {
            items.len() <= MAX_MEMBERS
                && items.iter().all(|item| walk_queue_bounds(item, depth + 1))
        }
        Value::Object(items) => {
            items.len() <= MAX_MEMBERS
                && items.iter().all(|(key, item)| {
                    key.len() <= MAX_KEY_BYTES && walk_queue_bounds(item, depth + 1)
                })
        }
        _ => true,
    }
}

pub(crate) fn queue_payload_fits(payload: &Value) -> bool {
    payload.is_object()
        && walk_queue_bounds(payload, 0)
        && serde_json::to_vec(payload)
            .map(|bytes| bytes.len() <= MAX_ENCODED_BYTES)
            .unwrap_or(false)
}

pub(crate) fn synthesize_delivered_event(
    company_id: i64,
    delivery_id: Option<i64>,
    delivery_code: Option<&str>,
    facts: &Value,
    part_index: usize,
    part_count: usize,
    line: &Value,
) -> Value {
    json!({
        "company_id": company_id,
        "delivery_id": delivery_id.unwrap_or(WORST_ID),
        "delivery_number": delivery_code.unwrap_or(WORST_NUMBER),
        "revision": WORST_ID,
        "status": "delivered",
        "order_id": facts["order_id"],
        "order_number": facts["order_number"],
        "order_revision": facts["order_revision"],
        "customer_kind": facts["customer_kind"],
        "customer_id": facts["customer_id"],
        "customer_code": facts["customer_code"],
        "reference": facts["reference"],
        "part_index": part_index,
        "part_count": part_count,
        "lines": [line],
    })
}

/// Validates that every line on a draft or shipped delivery will fit inside
/// `commerce/sales.delivery_delivered` v1 (`bilibi_queue::arguments::validate`)
/// when the delivery is later marked `delivered`.
pub(crate) fn validate_delivery_facts_publishable(
    company_id: i64,
    existing: Option<&Record>,
    facts: &Value,
) -> Result<()> {
    let Some(lines) = facts["lines"].as_array() else {
        return Ok(());
    };
    if lines.len() > MAX_MEMBERS {
        return Err(bilibi_agent_api::invalid(
            "lines",
            format!("Choose between 1 and {MAX_MEMBERS} order lines."),
        ));
    }
    let part_count = lines.len().max(1);
    for (index, line) in lines.iter().enumerate() {
        let label = line["line_number"]
            .as_i64()
            .map(|n| format!("Line {n}"))
            .or_else(|| {
                line["order_line_number"]
                    .as_i64()
                    .map(|n| format!("Order line {n}"))
            })
            .unwrap_or_else(|| format!("Line {}", index + 1));
        if let Some(lots) = line.get("lots").and_then(Value::as_array) {
            if lots.len() > MAX_MEMBERS {
                return Err(bilibi_agent_api::invalid(
                    "lines",
                    format!(
                        "{label}: allocate at most {MAX_MEMBERS} lots per delivery line; split larger shipments across another delivery order."
                    ),
                ));
            }
        }
        let payload = synthesize_delivered_event(
            company_id,
            existing.map(|r| r.id),
            existing.map(|r| r.code.as_str()),
            facts,
            index + 1,
            part_count,
            line,
        );
        if !queue_payload_fits(&payload) {
            return Err(bilibi_agent_api::invalid(
                "lines",
                format!(
                    "{label}: lot allocations exceed the 64 KB delivery event limit; split the shipment across another delivery order."
                ),
            ));
        }
    }
    Ok(())
}

/// Preview-time bound check when the parent order or delivery is a same-plan
/// `$ref` and full stored document facts do not exist yet.
pub(crate) fn validate_preview_line_lots_publishable(
    company_id: i64,
    reference: &str,
    part_index: usize,
    part_count: usize,
    line_number: i64,
    order_line_number: i64,
    quantity: Decimal,
    lots: &[(String, Decimal)],
    label: &str,
) -> Result<()> {
    if lots.len() > MAX_MEMBERS {
        return Err(bilibi_agent_api::invalid(
            "lines",
            format!(
                "{label}: allocate at most {MAX_MEMBERS} lots per delivery line; split larger shipments across another delivery order."
            ),
        ));
    }
    let mut synthetic_line = json!({
        "line_number": line_number,
        "order_line_number": order_line_number,
        "product_id": WORST_ID,
        "product_code": "PROD-PREVIEW",
        "description": "Preview item",
        "unit": "unit",
        "ordered_quantity": quantity.normalize().to_string(),
        "quantity": quantity.normalize().to_string(),
    });
    apply_lots_to_line(&mut synthetic_line, lots, quantity);
    let synthetic_facts = json!({
        "order_id": WORST_ID,
        "order_number": WORST_NUMBER,
        "order_revision": WORST_ID,
        "customer_kind": "company",
        "customer_id": WORST_ID,
        "customer_code": "customer",
        "reference": reference,
    });
    let payload = synthesize_delivered_event(
        company_id,
        None,
        None,
        &synthetic_facts,
        part_index,
        part_count.max(1),
        &synthetic_line,
    );
    if !queue_payload_fits(&payload) {
        return Err(bilibi_agent_api::invalid(
            "lines",
            format!(
                "{label}: lot allocations exceed the 64 KB delivery event limit; split the shipment across another delivery order."
            ),
        ));
    }
    Ok(())
}

/// Splits bounded packed lines from a Warehouse packing list into one or more
/// `commerce.sales.delivery.create` `lines` arrays so every resulting delivery
/// has at most 100 lines, unique `order_line_number`s per delivery, and every
/// `commerce/sales.delivery_delivered` v1 event fits within Queue bounds.
pub(crate) fn chunk_packed_delivery_lines(
    company_id: i64,
    order: &Record,
    reference: &str,
    packed_lines: Vec<PackedOrderLine<'_>>,
) -> Vec<Vec<Value>> {
    let header_facts = json!({
        "order_id": order.id,
        "order_number": order.code,
        "order_revision": order.revision,
        "customer_kind": order.facts["customer_kind"],
        "customer_id": order.facts["customer_id"],
        "customer_code": order.facts["customer_code"],
        "reference": reference,
    });

    struct Piece {
        order_line_number: i64,
        request_json: Value,
    }

    let mut pieces: Vec<Piece> = Vec::new();
    for item in packed_lines {
        if item.total_quantity <= Decimal::ZERO {
            continue;
        }
        if item.lots.is_empty() {
            pieces.push(Piece {
                order_line_number: item.order_line_number,
                request_json: json!({
                    "order_line_number": item.order_line_number,
                    "quantity": item.total_quantity.normalize().to_string(),
                }),
            });
            continue;
        }

        let allocated_total: Decimal = item.lots.iter().map(|(_, q)| *q).sum();
        let unallocated = (item.total_quantity - allocated_total).max(Decimal::ZERO);

        let mut line_chunks: Vec<(Decimal, Vec<(String, Decimal)>)> = Vec::new();
        let mut cur_lots: Vec<(String, Decimal)> = Vec::new();
        let mut cur_qty = Decimal::ZERO;

        for (code, qty) in item.lots {
            let mut candidate_lots = cur_lots.clone();
            candidate_lots.push((code.clone(), qty));
            let candidate_qty = (cur_qty + qty).normalize();

            let fits = if candidate_lots.len() > MAX_MEMBERS {
                false
            } else {
                let mut candidate_stored = json!({
                    "line_number": MAX_MEMBERS,
                    "order_line_number": item.order_line_number,
                    "product_id": item.original["product_id"],
                    "product_code": item.original["product_code"],
                    "description": text(item.original, "description"),
                    "unit": text(item.original, "unit"),
                    "ordered_quantity": item.original["quantity"],
                    "quantity": candidate_qty.to_string(),
                });
                apply_lots_to_line(&mut candidate_stored, &candidate_lots, candidate_qty);
                let payload = synthesize_delivered_event(
                    company_id,
                    None,
                    None,
                    &header_facts,
                    MAX_MEMBERS,
                    MAX_MEMBERS,
                    &candidate_stored,
                );
                queue_payload_fits(&payload)
            };

            if fits || cur_lots.is_empty() {
                cur_lots = candidate_lots;
                cur_qty = candidate_qty;
            } else {
                line_chunks.push((cur_qty, cur_lots));
                cur_lots = vec![(code, qty)];
                cur_qty = qty.normalize();
            }
        }
        if !cur_lots.is_empty() {
            line_chunks.push((cur_qty, cur_lots));
        }

        if unallocated > Decimal::ZERO {
            if let Some((last_qty, _)) = line_chunks.last_mut() {
                *last_qty = (*last_qty + unallocated).normalize();
            } else {
                line_chunks.push((unallocated.normalize(), Vec::new()));
            }
        }

        for (piece_qty, piece_lots) in line_chunks {
            let mut req = json!({
                "order_line_number": item.order_line_number,
                "quantity": piece_qty.normalize().to_string(),
            });
            if !piece_lots.is_empty() {
                req["lots"] = Value::Array(
                    piece_lots
                        .into_iter()
                        .map(|(code, qty)| {
                            json!({
                                "lot_code": code,
                                "quantity": qty.normalize().to_string(),
                            })
                        })
                        .collect(),
                );
            }
            pieces.push(Piece {
                order_line_number: item.order_line_number,
                request_json: req,
            });
        }
    }

    let mut deliveries: Vec<(Vec<i64>, Vec<Value>)> = Vec::new();
    for piece in pieces {
        if let Some((seen_lines, lines)) = deliveries.iter_mut().find(|(seen, lines)| {
            lines.len() < MAX_MEMBERS && !seen.contains(&piece.order_line_number)
        }) {
            seen_lines.push(piece.order_line_number);
            lines.push(piece.request_json);
        } else {
            deliveries.push((vec![piece.order_line_number], vec![piece.request_json]));
        }
    }
    deliveries.into_iter().map(|(_, lines)| lines).collect()
}
