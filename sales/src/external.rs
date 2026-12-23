//! Sales orders and delivery orders loaded from another system.
//!
//! The loader sets the source mark on create. While the mark is present the
//! other system is the master: status changes, release, cancel, invoicing and
//! new delivery orders are refused, and finishing the record publishes none of
//! the events Finance or Factory follow. Clearing the mark is a separate
//! capability used at cut-over.
use crate::{prepare, store, Record, MANAGE, MODULE};
use bilibi_agent_api::{
    Channels, Definitions, Error, Handler, Operation, OperationClient, OperationFuture,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::MutationTransaction;
use bilibi_events::NewEvent;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const LOAD: &str = "commerce.sales.external.load";
pub(crate) const CLEAR: &str = "commerce.sales.external.clear";
pub(crate) const LOADER: &str = "commerce-sales-load";
const FINISH: &str = "commerce.sales.external.finish";
const CLEAR_OP: &str = "commerce.sales.external.clear";
const MASTER: &str = "This record was loaded from another system, which is the master. It cannot change status, be released, be cancelled, be invoiced, or gain a delivery order here.";

#[derive(Clone, Debug)]
pub(crate) struct Mark {
    pub source: String,
    pub reference: String,
    pub on: String,
}

pub(crate) fn is_marked(record: &Record) -> bool {
    record
        .external_source
        .as_deref()
        .is_some_and(|source| !source.is_empty())
}

pub(crate) fn notice(record: &Record) -> String {
    match (
        record.external_source.as_deref(),
        record.external_reference.as_deref(),
        record.external_on.as_deref(),
    ) {
        (Some(source), Some(reference), Some(on))
            if !source.is_empty() && !reference.is_empty() && !on.is_empty() =>
        {
            format!(
                "Loaded from {source} on {on}. Reference {reference}. The other system is the master."
            )
        }
        _ => String::new(),
    }
}

pub(crate) fn master(field: &str) -> Error {
    bilibi_agent_api::invalid(field, MASTER)
}

fn present(v: &Value, key: &str) -> bool {
    v.get(key).is_some()
}

/// Reads the loader mark. Absent fields mean an ordinary create. Any one of
/// the three requires all three and the load capability.
pub(crate) async fn read_mark(
    c: &dyn OperationClient,
    scope: &Scope,
    v: &Value,
    company: i64,
) -> bilibi_agent_api::Result<Option<Mark>> {
    let any = present(v, "external_source")
        || present(v, "external_reference")
        || present(v, "external_on");
    if !any {
        return Ok(None);
    }
    if crate::authorize(c, scope, company, LOAD).await.is_err() {
        return Err(bilibi_agent_api::invalid(
            "external_source",
            "A person cannot record an external source. Use the data load.",
        ));
    }
    let source = prepare::required(v, "external_source", 80).map_err(|_| {
        bilibi_agent_api::invalid(
            "external_source",
            "Enter where this record came from, in 80 characters or fewer.",
        )
    })?;
    let reference = prepare::required(v, "external_reference", 200).map_err(|_| {
        bilibi_agent_api::invalid(
            "external_reference",
            "Enter the reference from the other system, in 200 characters or fewer.",
        )
    })?;
    let on = prepare::date(v, "external_on")?;
    Ok(Some(Mark {
        source,
        reference,
        on,
    }))
}

/// Attaches a create-time mark. A marked source order can only gain a delivery
/// that carries a mark of its own. `status: confirmed` is accepted on an order
/// create with a mark, and publishes no confirmation event.
pub(crate) async fn apply_create(
    c: &dyn OperationClient,
    scope: &Scope,
    v: &Value,
    kind: &str,
    order_marked: bool,
    prepared: &mut prepare::Prepared,
) -> bilibi_agent_api::Result<()> {
    if !matches!(kind, "order" | "delivery") {
        return Ok(());
    }
    let mark = read_mark(c, scope, v, prepared.company).await?;
    if order_marked && mark.is_none() {
        return Err(master("order_id"));
    }
    let Some(mark) = mark else {
        if kind == "order" && present(v, "status") {
            return Err(bilibi_agent_api::invalid(
                "status",
                "Status on create is only confirmed, and only with an external source.",
            ));
        }
        return Ok(());
    };
    if kind == "order" && present(v, "status") {
        if prepare::text(v, "status") != "confirmed" {
            return Err(bilibi_agent_api::invalid(
                "status",
                "An external order can be saved as confirmed, or left as draft.",
            ));
        }
        prepared.target = "confirmed".into();
    } else if kind != "order" && present(v, "status") {
        return Err(bilibi_agent_api::invalid(
            "status",
            "Save the delivery as a draft, then finish it with commerce.sales.external.finish.",
        ));
    }
    prepared.reason = format!("Loaded from {}", mark.source);
    prepared.external = Some(mark);
    Ok(())
}

fn kind_of(v: &Value) -> bilibi_agent_api::Result<&'static str> {
    match v.get("kind").and_then(Value::as_str) {
        Some("order") => Ok("order"),
        Some("delivery") => Ok("delivery"),
        _ => Err(bilibi_agent_api::invalid(
            "kind",
            "Choose an order or a delivery.",
        )),
    }
}

async fn load(
    c: &dyn OperationClient,
    scope: &Scope,
    v: &Value,
    capability: &str,
) -> bilibi_agent_api::Result<(String, Record)> {
    let company = prepare::integer(v, "company_id")?;
    crate::authorize(c, scope, company, capability).await?;
    crate::authorize(c, scope, company, MANAGE).await?;
    let kind = kind_of(v)?.to_owned();
    let record = crate::plan_refs::resolve_document(c, scope.tenant(), company, &kind, v).await?;
    if prepare::integer(v, "revision")? != record.revision {
        return Err(bilibi_agent_api::record_changed(record.revision));
    }
    Ok((kind, record))
}

fn writable(error: bilibi_company::WriteError) -> Error {
    match error {
        bilibi_company::WriteError::Archived => bilibi_agent_api::invalid(
            "company_id",
            "This company is archived; nothing in it can change.",
        ),
        bilibi_company::WriteError::NotFound => Error::NotFound,
        bilibi_company::WriteError::Access(error) => error.into(),
        _ => bilibi_database::Error::Internal.into(),
    }
}

async fn finish_record(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    v: &Value,
) -> bilibi_agent_api::Result<Value> {
    let company = prepare::integer(v, "company_id")?;
    let (kind, old) = load(tx.sql(), scope, v, LOAD).await?;
    if !is_marked(&old) {
        return Err(bilibi_agent_api::invalid(
            "status",
            "Only a record loaded from another system can be finished this way.",
        ));
    }
    let allowed = match kind.as_str() {
        "order" => matches!(old.status.as_str(), "draft" | "confirmed"),
        "delivery" => matches!(old.status.as_str(), "draft" | "shipped"),
        _ => false,
    };
    if !allowed {
        return Err(bilibi_agent_api::invalid(
            "status",
            format!(
                "A {} in status {} cannot be finished. Finish an open order or an open delivery.",
                if kind == "order" {
                    "sales order"
                } else {
                    "delivery order"
                },
                old.status
            ),
        ));
    }
    bilibi_company::require_writable(tx.sql(), scope, company, true)
        .await
        .map_err(writable)?;
    let facts = old.facts.clone();
    let shipping = old.shipping.clone();
    let custom_fields = old.custom_fields.clone();
    let code = old.code.clone();
    let record = store::apply(
        tx,
        scope,
        company,
        &kind,
        &code,
        Some(old),
        facts,
        shipping,
        custom_fields,
        "finished",
        "Finished in the other system",
        None,
        None,
    )
    .await?;
    Ok(json!({
        "id": record.id,
        "number": record.code,
        "record": record.snapshot(),
    }))
}

async fn publish_confirmation(
    tx: &mut MutationTransaction<'_>,
    record: &Record,
) -> bilibi_agent_api::Result<()> {
    let services = crate::operations::services()?;
    let lines = record.facts["lines"]
        .as_array()
        .ok_or(bilibi_database::Error::Internal)?;
    let subject = format!("order:{}", record.id);
    for (index, line) in lines.iter().enumerate() {
        let payload = json!({
            "company_id": record.company_id,
            "order_id": record.id,
            "order_number": record.code,
            "revision": record.revision,
            "order_status": record.status,
            "quotation_id": record.facts["quotation_id"],
            "customer_kind": record.facts["customer_kind"],
            "customer_id": record.facts["customer_id"],
            "customer_code": record.facts["customer_code"],
            "currency_code": record.facts["currency_code"],
            "incoterm_code": record.facts["incoterm_code"],
            "payment_term_code": record.facts["payment_term_code"],
            "payment_term_rule_kind": record.facts["payment_term_rule_kind"],
            "payment_term_net_days": record.facts["payment_term_net_days"],
            "shipping": record.shipping,
            "custom_fields": record.custom_fields,
            "subtotal": record.facts["subtotal"],
            "tax_total": record.facts["tax_total"],
            "total": record.facts["total"],
            "part_index": index + 1,
            "part_count": lines.len(),
            "lines": [line]
        });
        services
            .events
            .record(
                tx,
                NewEvent {
                    name: crate::operations::STATUS_CHANGED,
                    subject: &subject,
                    key: &format!(
                        "order:{}:revision:{}:status:line:{}",
                        record.id,
                        record.revision,
                        index + 1
                    ),
                    payload: payload.clone(),
                },
            )
            .await?;
        if record.status == "confirmed" {
            services
                .events
                .record(
                    tx,
                    NewEvent {
                        name: crate::operations::CONFIRMED,
                        subject: &subject,
                        key: &format!(
                            "order:{}:revision:{}:confirmed:line:{}",
                            record.id,
                            record.revision,
                            index + 1
                        ),
                        payload,
                    },
                )
                .await?;
        }
    }
    Ok(())
}

async fn clear_record(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    v: &Value,
) -> bilibi_agent_api::Result<Value> {
    let company = prepare::integer(v, "company_id")?;
    let (kind, old) = load(tx.sql(), scope, v, CLEAR).await?;
    if !is_marked(&old) {
        return Err(bilibi_agent_api::invalid(
            "external_source",
            "This record has no external source to clear.",
        ));
    }
    bilibi_company::require_writable(tx.sql(), scope, company, true)
        .await
        .map_err(writable)?;
    let tenant = scope.tenant();
    let user = scope.user();
    let impersonator = scope.impersonator().map(|operator| operator.user());
    let id = old.id;
    let revision = old.revision;
    let status = old.status.clone();
    let reason = "External source cleared";
    let saved = tx
        .mutate(move |sql| {
            Box::pin(async move {
                let row = sql
                    .query_opt(
                        "UPDATE commerce_sales_documents SET external_source=NULL, external_reference=NULL, external_on=NULL, revision=revision+1 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind=$4 AND revision=$5 AND external_source IS NOT NULL RETURNING id, revision, number::text, status, facts, shipping, custom_fields, external_source, external_reference, external_on::text",
                        &[&tenant, &company, &id, &kind, &revision],
                    )
                    .await?
                    .ok_or(bilibi_database::Error::Conflict)?;
                let saved = store::record_from_row(&row, &kind, company)?;
                let history = sql
                    .query_one(
                        "INSERT INTO commerce_sales_history(tenant_id,company_id,document_id,from_status,to_status,user_id,impersonator_id,reason) VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id",
                        &[&tenant, &company, &id, &status, &status, &user, &impersonator, &reason],
                    )
                    .await?;
                Ok((
                    saved,
                    vec![
                        bilibi_database::Change {
                            kind: format!("commerce.sales.{kind}"),
                            id,
                            old: json!({"external_source": true}),
                            new: json!({"external_source": null, "revision": revision + 1}),
                        },
                        bilibi_database::Change {
                            kind: "commerce.sales.history".into(),
                            id: history.try_get(0)?,
                            old: json!({}),
                            new: json!({"document_id": id, "reason": reason}),
                        },
                    ],
                ))
            })
        })
        .await?;
    if saved.kind == "order" && saved.status == "confirmed" {
        publish_confirmation(tx, &saved).await?;
    }
    Ok(json!({
        "id": saved.id,
        "number": saved.code,
        "record": saved.snapshot(),
    }))
}

struct ExternalWrite(&'static str);

impl WriteHandler for ExternalWrite {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn in_import_picker(&self) -> bool {
        false
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        let action = self.0;
        Box::pin(async move {
            let capability = if action == "finish" { LOAD } else { CLEAR };
            let (_, record) = load(c, s, v, capability).await?;
            Ok(json!({
                "id": record.id,
                "number": record.code,
                "status": if action == "finish" { "finished" } else { record.status.as_str() },
                "external_source": if action == "finish" { record.external_source.clone() } else { None },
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
        let action = self.0;
        Box::pin(async move {
            if action == "finish" {
                Ok(finish_record(tx, s, v).await?.into())
            } else {
                Ok(clear_record(tx, s, v).await?.into())
            }
        })
    }
}

fn input_schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "revision", "kind"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "id": {"type": "integer", "minimum": 1},
            "number": {"type": "string", "maxLength": 32},
            "revision": {"type": "integer", "minimum": 1},
            "kind": {"type": "string", "enum": ["order", "delivery"]}
        }
    })
}

fn output_schema() -> Value {
    json!({
        "type": "object",
        "required": ["id", "number", "record"],
        "properties": {
            "id": {"type": "integer"},
            "number": {"type": "string"},
            "record": {"type": "object"}
        }
    })
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "commerce/sales.external",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Definitions {
            operations: &[
                Operation {
                    key: FINISH,
                    title: "Finish a loaded order or delivery",
                    summary: "Mark a sales order or delivery order that was loaded from another system as finished. Does not publish the events that make Finance prepare an invoice or Factory move stock.",
                    keywords: &["sales", "order", "delivery", "external", "finished"],
                    capability: LOAD,
                    input: input_schema,
                    output: output_schema,
                    handler: Handler::SafeWrite(&ExternalWrite("finish")),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: CLEAR_OP,
                    title: "Clear an external source",
                    summary: "Take the external source off a sales order or delivery order so the record is ordinary. Needs commerce.sales.external.clear.",
                    keywords: &["sales", "order", "delivery", "external", "cut-over"],
                    capability: CLEAR,
                    input: input_schema,
                    output: output_schema,
                    handler: Handler::SafeWrite(&ExternalWrite("clear")),
                    channels: Channels::Every,
                    step_up: &[],
                },
            ],
            guides: &[],
        },
    )
}
