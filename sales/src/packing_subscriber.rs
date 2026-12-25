//! Durable Base Events subscriber for Supply Chain `warehouse.packing_completed` v1.
//!
//! Stages each packed-line event idempotently per packing list. Once all
//! `part_count` parts arrive for a sales-order packing list, hands off to a
//! `commerce/sales` Queue worker running as `commerce-sales` that calls the
//! `commerce.sales.delivery.create` contract, bounded by the order's open
//! quantities and recording the source packing list.
use crate::{
    delivery,
    delivery_lots::{chunk_packed_delivery_lines, PackedOrderLine},
    prepare::text,
    store, MANAGE, MODULE,
};
use bilibi_agent_api::{
    job::{JobContracts, PrincipalWrite, PRINCIPAL_WRITES},
    Error as AgentError,
};
use bilibi_authz::SystemScope;
use bilibi_database::{Change, Db, Error, MutationTransaction, Result};
use bilibi_events::{Event, Handoff, On, Subscribe, Subscriber, SubscriberFuture, SUBSCRIBERS};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_queue::{
    Execution, Handler, HandlerBinding, HandlerFuture, HandlerService, Outcome,
    Worker as QueueWorker, HANDLERS, WORKERS,
};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::BTreeMap, str::FromStr, sync::Arc};
use tokio_postgres::Transaction;

pub(crate) const PACKING_COMPLETED_EVENT: &str = "supply_chain/warehouse.packing_completed";
pub(crate) const PACKING_SUBSCRIBER: &str = "commerce/sales.packing_completed";
pub(crate) const PACKING_PRINCIPAL: &str = "commerce-sales";
pub(crate) const PACKING_WORKER: &str = "commerce/sales/packing-delivery";
pub(crate) const PACKING_WORKER_SERVICE: &str = "commerce/sales.packing_delivery_worker";
const PART_CHANGE_KIND: &str = "commerce_sales_packing_part";
const INTAKE_CHANGE_KIND: &str = "commerce_sales_packing_intake";

macro_rules! provenance {
    () => {
        Provenance {
            module: MODULE,
            source: file!(),
            line: line!(),
        }
    };
}

inventory::submit! {
    Contribution::new(
        SUBSCRIBERS,
        PACKING_SUBSCRIBER,
        provenance!(),
        &Subscriber {
            events: &[On {
                event: PACKING_COMPLETED_EVENT,
                versions: &[1],
            }],
            handler: &PackingCompletedSubscriber,
        },
    )
}

inventory::submit! {
    Contribution::new(
        WORKERS,
        PACKING_WORKER,
        provenance!(),
        &QueueWorker {
            max_attempts: 100,
            validate: worker_arguments,
        },
    )
}

inventory::submit! {
    Contribution::new(
        HANDLERS,
        PACKING_WORKER,
        provenance!(),
        &HandlerBinding {
            service: PACKING_WORKER_SERVICE,
            capability: MANAGE,
        },
    )
}

inventory::submit! {
    Contribution::new(
        PRINCIPAL_WRITES,
        "commerce.sales.delivery.create",
        provenance!(),
        &PrincipalWrite {
            principals: &[PACKING_PRINCIPAL],
        },
    )
}

pub(crate) fn worker_service(jobs: Arc<JobContracts>) -> Arc<HandlerService> {
    Arc::new(HandlerService(Arc::new(PackingDeliveryWorker { jobs })))
}

fn worker_arguments(args: Value) -> Result<Value> {
    if args.as_object().is_some_and(|obj| {
        obj.len() == 1
            && obj
                .get("intake_id")
                .and_then(Value::as_i64)
                .is_some_and(|id| id > 0)
    }) {
        Ok(args)
    } else {
        Err(Error::Invalid)
    }
}

struct PackingCompletedSubscriber;

impl Subscribe for PackingCompletedSubscriber {
    fn handle<'a>(
        &'a self,
        tx: &'a Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move { accept_event(tx, scope.tenant(), event).await })
    }

    fn handoff(&self, _event: &Event, changes: &[Change]) -> Option<Handoff> {
        let intake_id = changes.iter().find_map(|change| {
            (change.kind == PART_CHANGE_KIND
                && change.new.get("ready").and_then(Value::as_bool) == Some(true))
            .then(|| change.new.get("intake_id").and_then(Value::as_i64))
            .flatten()
            .filter(|id| *id > 0)
        })?;
        Some(Handoff {
            worker: PACKING_WORKER,
            principal: PACKING_PRINCIPAL,
            args: json!({ "intake_id": intake_id }),
        })
    }
}

struct ParsedPart {
    company_id: i64,
    packing_list_id: i64,
    packing_number: String,
    picking_list_id: Option<i64>,
    picking_number: Option<String>,
    sales_order_id: Option<i64>,
    sales_order_number: String,
    ship_to: String,
    reference: String,
    part_index: i32,
    part_count: i32,
    source_order_line_number: Option<i32>,
    product_id: Option<i64>,
    item_ref: String,
    description: String,
    unit: String,
    lot_code: Option<String>,
    quantity: Decimal,
    package_facts: Value,
}

fn parse_part(payload: &Value) -> Result<ParsedPart> {
    let company_id = req_pos_i64(payload.get("company_id"))?;
    let packing_list_id = req_pos_i64(payload.get("packing_list_id"))?;
    let packing_number = req_num_or_str(payload.get("packing_number"), 64)?;
    let picking_list_id = opt_pos_i64(payload.get("picking_list_id"))?;
    let picking_number = opt_num_or_str(payload.get("picking_number"), 64)?;
    let sales_order_id = opt_pos_i64(payload.get("sales_order_id"))?;
    let sales_order_number =
        opt_num_or_str(payload.get("sales_order_number"), 64)?.unwrap_or_default();
    let ship_to = opt_str(payload.get("ship_to"), 1600)?.unwrap_or_default();
    let reference = opt_str(payload.get("reference"), 200)?.unwrap_or_default();
    let part_index = req_pos_i32(payload.get("part_index"))?;
    let part_count = req_pos_i32(payload.get("part_count"))?;
    if part_index > part_count {
        return Err(Error::Invalid);
    }
    let line = payload
        .get("line")
        .and_then(Value::as_object)
        .ok_or(Error::Invalid)?;
    let source_order_line_number = match line.get("source_order_line_number") {
        None | Some(Value::Null) => None,
        Some(v) => Some(req_pos_i32(Some(v))?),
    };
    let product_id = opt_pos_i64(line.get("product_id"))?;
    let item_ref = opt_str(line.get("item_ref"), 100)?.unwrap_or_default();
    let description = opt_str(line.get("description"), 500)?.unwrap_or_default();
    let unit = opt_str(line.get("unit"), 80)?.unwrap_or_default();
    let lot_code = opt_lot_code(line.get("lot_code"))?;
    let quantity = req_positive_decimal(line.get("quantity"))?;
    let package_facts = match payload.get("package") {
        None | Some(Value::Null) => json!({}),
        Some(v) if v.is_object() => v.clone(),
        Some(_) => return Err(Error::Invalid),
    };
    Ok(ParsedPart {
        company_id,
        packing_list_id,
        packing_number,
        picking_list_id,
        picking_number,
        sales_order_id,
        sales_order_number,
        ship_to,
        reference,
        part_index,
        part_count,
        source_order_line_number,
        product_id,
        item_ref,
        description,
        unit,
        lot_code,
        quantity,
        package_facts,
    })
}

async fn accept_event(sql: &Transaction<'_>, tenant: i64, event: &Event) -> Result<Vec<Change>> {
    if event.id <= 0
        || event.key.is_empty()
        || event.key.len() > 200
        || event.key.chars().any(char::is_control)
        || event.name != PACKING_COMPLETED_EVENT
        || event.version != 1
    {
        return Err(Error::Invalid);
    }
    let part = parse_part(&event.payload)?;

    bilibi_company::require_writable_in(sql, tenant, part.company_id, true)
        .await
        .map_err(|err| match err {
            bilibi_company::WriteError::NotFound => Error::NotFound,
            bilibi_company::WriteError::Archived => Error::Conflict,
            bilibi_company::WriteError::Access(e) => e,
            _ => Error::Internal,
        })?;

    let seen = sql
        .query_opt(
            "SELECT id FROM commerce_sales_packing_parts \
             WHERE tenant_id=$1 AND (event_id=$2 OR event_key=$3) LIMIT 1",
            &[&tenant, &event.id, &event.key],
        )
        .await?;
    if seen.is_some() {
        return Ok(Vec::new());
    }

    // Packing lists without a source sales order cannot produce a sales delivery order.
    let Some(sales_order_id) = part.sales_order_id else {
        return Ok(Vec::new());
    };

    let intake_row = sql
        .query_one(
            "INSERT INTO commerce_sales_packing_intakes \
             (tenant_id, company_id, packing_list_id, packing_number, picking_list_id, \
              picking_number, sales_order_id, sales_order_number, ship_to, reference, part_count) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11) \
             ON CONFLICT (tenant_id, company_id, packing_list_id) DO UPDATE SET \
               packing_number = EXCLUDED.packing_number, \
               picking_list_id = COALESCE(commerce_sales_packing_intakes.picking_list_id, EXCLUDED.picking_list_id), \
               picking_number = COALESCE(commerce_sales_packing_intakes.picking_number, EXCLUDED.picking_number), \
               sales_order_number = CASE WHEN commerce_sales_packing_intakes.sales_order_number = '' THEN EXCLUDED.sales_order_number ELSE commerce_sales_packing_intakes.sales_order_number END, \
               ship_to = CASE WHEN commerce_sales_packing_intakes.ship_to = '' THEN EXCLUDED.ship_to ELSE commerce_sales_packing_intakes.ship_to END, \
               reference = CASE WHEN commerce_sales_packing_intakes.reference = '' THEN EXCLUDED.reference ELSE commerce_sales_packing_intakes.reference END, \
               part_count = GREATEST(commerce_sales_packing_intakes.part_count, EXCLUDED.part_count), \
               updated_at = now() \
             RETURNING id, sales_order_id",
            &[
                &tenant,
                &part.company_id,
                &part.packing_list_id,
                &part.packing_number,
                &part.picking_list_id,
                &part.picking_number,
                &sales_order_id,
                &part.sales_order_number,
                &part.ship_to,
                &part.reference,
                &part.part_count,
            ],
        )
        .await?;
    let intake_id: i64 = intake_row.try_get(0)?;
    let existing_order_id: i64 = intake_row.try_get(1)?;
    if existing_order_id != sales_order_id {
        return Err(Error::Invalid);
    }

    let inserted = sql
        .query_opt(
            "INSERT INTO commerce_sales_packing_parts \
             (tenant_id, company_id, intake_id, part_index, event_id, event_key, \
              source_order_line_number, product_id, item_ref, description, unit, \
              lot_code, quantity, package_facts) \
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14) \
             ON CONFLICT DO NOTHING RETURNING id",
            &[
                &tenant,
                &part.company_id,
                &intake_id,
                &part.part_index,
                &event.id,
                &event.key,
                &part.source_order_line_number,
                &part.product_id,
                &part.item_ref,
                &part.description,
                &part.unit,
                &part.lot_code,
                &part.quantity,
                &part.package_facts,
            ],
        )
        .await?;
    let Some(part_row) = inserted else {
        return Ok(Vec::new());
    };
    let part_id: i64 = part_row.try_get(0)?;

    let count_row = sql
        .query_one(
            "SELECT count(*)::integer FROM commerce_sales_packing_parts \
             WHERE tenant_id=$1 AND intake_id=$2",
            &[&tenant, &intake_id],
        )
        .await?;
    let received: i32 = count_row.try_get(0)?;

    let status_row = sql
        .query_one(
            "UPDATE commerce_sales_packing_intakes \
             SET parts_received = LEAST(part_count, $3), \
                 status = CASE WHEN status = 'staging' AND $3 >= part_count THEN 'ready' ELSE status END, \
                 updated_at = now() \
             WHERE tenant_id=$1 AND id=$2 \
             RETURNING status",
            &[&tenant, &intake_id, &received],
        )
        .await?;
    let status: String = status_row.try_get(0)?;

    Ok(vec![Change {
        kind: PART_CHANGE_KIND.into(),
        id: part_id,
        old: json!({}),
        new: json!({
            "intake_id": intake_id,
            "packing_list_id": part.packing_list_id,
            "part_index": part.part_index,
            "ready": status == "ready",
        }),
    }])
}

struct PackingDeliveryWorker {
    jobs: Arc<JobContracts>,
}

impl Handler for PackingDeliveryWorker {
    fn perform<'a>(
        &'a self,
        db: &'a mut Db,
        execution: &'a Execution,
        args: Value,
    ) -> HandlerFuture<'a> {
        Box::pin(async move {
            let Some(intake_id) = args
                .get("intake_id")
                .and_then(Value::as_i64)
                .filter(|id| *id > 0)
            else {
                return Outcome::Cancel("invalid_packing_intake");
            };
            let Some(scope) = execution.scope().cloned() else {
                return Outcome::Cancel("actor_refused");
            };
            let client = match db.get_mut().await {
                Ok(client) => client,
                Err(_) => return Outcome::Retry("packing_delivery_unavailable"),
            };
            let mut tx = match execution
                .begin(client, "commerce.sales.packing.delivery")
                .await
            {
                Ok(tx) => tx,
                Err(Error::Unauthorized | Error::Forbidden) => {
                    return Outcome::Cancel("actor_refused");
                }
                Err(Error::Conflict) => return Outcome::Cancel("claim_lost"),
                Err(_) => return Outcome::Retry("packing_delivery_unavailable"),
            };

            match process_intake(&self.jobs, &mut tx, execution, &scope, intake_id).await {
                Ok(Outcome::Completed) => match tx.commit().await {
                    Ok(()) => Outcome::Completed,
                    Err(_) => Outcome::Retry("packing_delivery_unavailable"),
                },
                Ok(outcome) => {
                    let _ = tx.rollback().await;
                    outcome
                }
                Err(_) => {
                    let _ = tx.rollback().await;
                    Outcome::Retry("packing_delivery_unavailable")
                }
            }
        })
    }
}

async fn process_intake(
    jobs: &JobContracts,
    tx: &mut MutationTransaction<'_>,
    execution: &Execution,
    scope: &Scope,
    intake_id: i64,
) -> Result<Outcome> {
    let tenant = scope.tenant();
    let Some(row) = tx
        .sql()
        .query_opt(
            "SELECT company_id, packing_list_id, packing_number, sales_order_id, \
                    ship_to, reference, status, delivery_id \
             FROM commerce_sales_packing_intakes \
             WHERE tenant_id=$1 AND id=$2 \
             FOR UPDATE",
            &[&tenant, &intake_id],
        )
        .await?
    else {
        return Ok(Outcome::Cancel("intake_not_found"));
    };

    let company_id: i64 = row.try_get("company_id")?;
    let packing_list_id: i64 = row.try_get("packing_list_id")?;
    let packing_number: String = row.try_get("packing_number")?;
    let sales_order_id: i64 = row.try_get("sales_order_id")?;
    let ship_to: String = row.try_get("ship_to")?;
    let reference: String = row.try_get("reference")?;
    let status: String = row.try_get("status")?;
    let delivery_id: Option<i64> = row.try_get("delivery_id")?;

    if delivery_id.is_some() || matches!(status.as_str(), "created" | "skipped") {
        return Ok(Outcome::Completed);
    }
    if status != "ready" {
        return Ok(Outcome::Retry("packing_parts_pending"));
    }

    if let Err(err) = bilibi_company::require_writable(tx.sql(), scope, company_id, true).await {
        return Ok(match err {
            bilibi_company::WriteError::Archived => Outcome::Retry("company_archived"),
            bilibi_company::WriteError::NotFound => Outcome::Cancel("company_not_found"),
            bilibi_company::WriteError::Access(Error::Unauthorized | Error::Forbidden) => {
                Outcome::Cancel("actor_refused")
            }
            _ => Outcome::Retry("packing_delivery_unavailable"),
        });
    }

    if let Some(existing_row) = tx
        .sql()
        .query_opt(
            "SELECT id FROM commerce_sales_documents \
             WHERE tenant_id=$1 AND company_id=$2 AND kind='delivery' \
               AND facts->>'packing_list_id' IS NOT NULL \
               AND (facts->>'packing_list_id')::bigint=$3 \
             ORDER BY id ASC \
             LIMIT 1",
            &[&tenant, &company_id, &packing_list_id],
        )
        .await?
    {
        let existing_id: i64 = existing_row.try_get(0)?;
        mark_created(tx, tenant, intake_id, existing_id).await?;
        return Ok(Outcome::Completed);
    }

    let Some(order) = store::get(tx.sql(), tenant, company_id, "order", sales_order_id).await?
    else {
        return Ok(Outcome::Cancel("sales_order_not_found"));
    };
    if order.status == "cancelled" {
        mark_skipped(tx, tenant, intake_id, "order_cancelled").await?;
        return Ok(Outcome::Completed);
    }
    if order.status != "confirmed" {
        return Ok(Outcome::Cancel("sales_order_not_confirmed"));
    }

    let part_rows = tx
        .sql()
        .query(
            "SELECT source_order_line_number, lot_code, quantity::text, \
                    legacy_lot_code IS NOT NULL AND lot_code IS NULL AS needs_review \
             FROM commerce_sales_packing_parts \
             WHERE tenant_id=$1 AND company_id=$2 AND intake_id=$3 \
             ORDER BY part_index",
            &[&tenant, &company_id, &intake_id],
        )
        .await?;

    let mut packed_by_line: BTreeMap<i64, Vec<(Option<String>, Decimal)>> = BTreeMap::new();
    for prow in part_rows {
        // Never turn an unverified legacy prefix into an oldest-stock issue.
        if prow.try_get::<_, bool>("needs_review")? {
            return Ok(Outcome::Cancel("verify_packing_lot"));
        }
        let Some(line_no) = prow.try_get::<_, Option<i32>>(0)? else {
            continue;
        };
        let lot_code = prow.try_get::<_, Option<String>>(1)?.and_then(|raw| {
            let trimmed = raw.trim();
            (!trimmed.is_empty()).then(|| trimmed.to_owned())
        });
        let qty_str: String = prow.try_get(2)?;
        let qty = Decimal::from_str(qty_str.trim()).map_err(|_| Error::Internal)?;
        packed_by_line
            .entry(i64::from(line_no))
            .or_default()
            .push((lot_code, qty));
    }
    if packed_by_line.is_empty() {
        mark_skipped(tx, tenant, intake_id, "no_order_lines").await?;
        return Ok(Outcome::Completed);
    }

    let used = delivery::quantities(tx.sql(), scope, company_id, sales_order_id)
        .await
        .map_err(|_| Error::Internal)?;
    let order_lines = order.facts["lines"].as_array().ok_or(Error::Internal)?;

    let mut packed_lines: Vec<PackedOrderLine<'_>> = Vec::new();
    for (order_line_number, parts) in packed_by_line {
        let Some(orig) = order_lines
            .iter()
            .find(|l| l["line_number"].as_i64() == Some(order_line_number))
        else {
            continue;
        };
        let ordered = Decimal::from_str(text(orig, "quantity")).map_err(|_| Error::Internal)?;
        let reserved = used
            .get(&order_line_number)
            .copied()
            .unwrap_or_default()
            .reserved;
        let mut remaining_avail = (ordered - reserved).max(Decimal::ZERO);
        let mut bounded = Decimal::ZERO;
        let mut lots: Vec<(String, Decimal)> = Vec::new();
        for (lot_code, part_qty) in parts {
            if remaining_avail <= Decimal::ZERO {
                break;
            }
            let take = part_qty.min(remaining_avail).normalize();
            if take <= Decimal::ZERO {
                continue;
            }
            remaining_avail -= take;
            bounded += take;
            if let Some(code) = lot_code {
                if let Some((_, existing)) = lots.iter_mut().find(|(c, _)| *c == code) {
                    *existing = (*existing + take).normalize();
                } else {
                    lots.push((code, take));
                }
            }
        }
        let bounded = bounded.normalize();
        if bounded > Decimal::ZERO {
            packed_lines.push(PackedOrderLine {
                order_line_number,
                original: orig,
                total_quantity: bounded,
                lots,
            });
        }
    }

    let chunks = chunk_packed_delivery_lines(company_id, &order, &reference, packed_lines);
    if chunks.is_empty() {
        mark_skipped(tx, tenant, intake_id, "no_open_quantity").await?;
        return Ok(Outcome::Completed);
    }

    let multi_chunk = chunks.len() > 1;
    let mut first_created_id: Option<i64> = None;
    for (idx, chunk_lines) in chunks.into_iter().enumerate() {
        let mut input = json!({
            "company_id": company_id,
            "order_id": sales_order_id,
            "packing_list_id": packing_list_id,
            "packing_number": packing_number,
            "lines": chunk_lines,
        });
        if multi_chunk {
            input["packing_chunk"] = json!((idx + 1) as i64);
        }
        if !ship_to.is_empty() {
            input["ship_to"] = json!(ship_to);
        }
        if !reference.is_empty() {
            input["reference"] = json!(reference);
        }

        match jobs
            .commit(tx, execution, "commerce.sales.delivery.create", &input)
            .await
        {
            Ok(out) => {
                let created_id = out["result"]["id"]
                    .as_i64()
                    .filter(|id| *id > 0)
                    .ok_or(Error::Internal)?;
                if first_created_id.is_none() {
                    first_created_id = Some(created_id);
                }
            }
            Err(AgentError::Backend(Error::Unauthorized | Error::Forbidden)) => {
                return Ok(Outcome::Cancel("actor_refused"));
            }
            Err(AgentError::Backend(Error::Conflict)) => {
                return Ok(Outcome::Retry("packing_delivery_conflict"));
            }
            Err(AgentError::Backend(Error::NotFound)) => {
                return Ok(Outcome::Cancel("sales_order_not_found"));
            }
            Err(AgentError::InvalidInput(_)) => {
                return Ok(Outcome::Cancel("invalid_delivery_input"));
            }
            Err(_) => return Ok(Outcome::Retry("packing_delivery_unavailable")),
        }
    }

    let created_id = first_created_id.ok_or(Error::Internal)?;
    mark_created(tx, tenant, intake_id, created_id).await?;
    Ok(Outcome::Completed)
}

async fn mark_created(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    intake_id: i64,
    delivery_id: i64,
) -> Result<()> {
    tx.mutate(move |sql| {
        Box::pin(async move {
            sql.execute(
                "UPDATE commerce_sales_packing_intakes \
                 SET status='created', delivery_id=$3, skip_reason=NULL, updated_at=now() \
                 WHERE tenant_id=$1 AND id=$2",
                &[&tenant, &intake_id, &delivery_id],
            )
            .await?;
            Ok((
                (),
                vec![Change {
                    kind: INTAKE_CHANGE_KIND.into(),
                    id: intake_id,
                    old: json!({ "status": "ready" }),
                    new: json!({ "status": "created", "delivery_id": delivery_id }),
                }],
            ))
        })
    })
    .await
}

async fn mark_skipped(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    intake_id: i64,
    reason: &'static str,
) -> Result<()> {
    tx.mutate(move |sql| {
        Box::pin(async move {
            sql.execute(
                "UPDATE commerce_sales_packing_intakes \
                 SET status='skipped', skip_reason=$3, updated_at=now() \
                 WHERE tenant_id=$1 AND id=$2",
                &[&tenant, &intake_id, &reason],
            )
            .await?;
            Ok((
                (),
                vec![Change {
                    kind: INTAKE_CHANGE_KIND.into(),
                    id: intake_id,
                    old: json!({ "status": "ready" }),
                    new: json!({ "status": "skipped", "skip_reason": reason }),
                }],
            ))
        })
    })
    .await
}

fn req_pos_i64(value: Option<&Value>) -> Result<i64> {
    value
        .and_then(Value::as_i64)
        .filter(|id| *id > 0)
        .ok_or(Error::Invalid)
}

fn opt_pos_i64(value: Option<&Value>) -> Result<Option<i64>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(v) => v
            .as_i64()
            .filter(|id| *id > 0)
            .map(Some)
            .ok_or(Error::Invalid),
    }
}

fn req_pos_i32(value: Option<&Value>) -> Result<i32> {
    let raw = req_pos_i64(value)?;
    i32::try_from(raw).map_err(|_| Error::Invalid)
}

fn opt_lot_code(value: Option<&Value>) -> Result<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let raw = value.as_str().ok_or(Error::Invalid)?.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.chars().count() > 255 || raw.chars().any(char::is_control) {
        return Err(Error::Invalid);
    }
    Ok(Some(raw.to_owned()))
}

fn opt_str(value: Option<&Value>, max_chars: usize) -> Result<Option<String>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_null() {
        return Ok(None);
    }
    let raw = value.as_str().ok_or(Error::Invalid)?.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.contains('\0') {
        return Err(Error::Invalid);
    }
    Ok(Some(raw.chars().take(max_chars).collect()))
}

fn req_num_or_str(value: Option<&Value>, max_chars: usize) -> Result<String> {
    opt_num_or_str(value, max_chars)?.ok_or(Error::Invalid)
}

fn opt_num_or_str(value: Option<&Value>, max_chars: usize) -> Result<Option<String>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => {
            let s = n.to_string();
            if s.chars().count() > max_chars {
                return Err(Error::Invalid);
            }
            Ok(Some(s))
        }
        Some(Value::String(_)) => opt_str(value, max_chars),
        Some(_) => Err(Error::Invalid),
    }
}

fn req_positive_decimal(value: Option<&Value>) -> Result<Decimal> {
    let raw = value
        .and_then(Value::as_str)
        .map(str::trim)
        .ok_or(Error::Invalid)?;
    let d = Decimal::from_str(raw).map_err(|_| Error::Invalid)?;
    if d <= Decimal::ZERO || d.scale() > 4 || d > Decimal::from(999_999_999_i64) {
        return Err(Error::Invalid);
    }
    Ok(d)
}
