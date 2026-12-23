//! Sales orders and delivery orders loaded from another system.
//!
//! The loader sets the source mark on create. While the mark is present the
//! other system is the master: status changes, release, cancel, invoicing and
//! new delivery orders are refused, and finishing the record publishes none of
//! the events Finance or Factory follow.
use crate::{prepare, store, Record, MANAGE, MODULE};
use bilibi_agent_api::{
    Channels, Definitions, Error, Guide, Handler, Operation, OperationClient, OperationFuture,
    WriteHandler, DEFINITIONS,
};
use bilibi_database::MutationTransaction;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const LOAD: &str = "commerce.sales.external.load";
pub(crate) const LOADER: &str = "commerce-sales-load";
const FINISH: &str = "commerce.sales.external.finish";
const EXTERNAL_GUIDE: &str = "The system principal commerce-sales-load holds commerce.sales.external.load and may pass external_source, external_reference, and external_on on commerce.sales.order.create (with optional status: \"confirmed\") and commerce.sales.delivery.create. Marked records cannot change status, be invoiced, or be cancelled here; finish an open marked order or delivery with commerce.sales.external.finish. There is no clear operation. A finished record is not Cancelled and does not publish order_confirmed, order_status_changed, or delivery_delivered.";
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

pub(crate) fn refuse_fields(v: &Value, context: &str) -> bilibi_agent_api::Result<()> {
    for key in ["external_source", "external_reference", "external_on"] {
        if present(v, key) {
            return Err(bilibi_agent_api::invalid(
                key,
                format!("External source fields cannot be set on {context}."),
            ));
        }
    }
    if present(v, "status") {
        return Err(bilibi_agent_api::invalid(
            "status",
            format!("Status cannot be set on {context}."),
        ));
    }
    Ok(())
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
/// create with a mark and at least one line, and publishes no confirmation event.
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
    if kind == "delivery" && present(v, "status") {
        return Err(bilibi_agent_api::invalid(
            "status",
            "Save the delivery as a draft, then finish it with commerce.sales.external.finish.",
        ));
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
        if !prepared.facts["lines"]
            .as_array()
            .is_some_and(|a| !a.is_empty())
        {
            return Err(bilibi_agent_api::invalid(
                "lines",
                "Add at least one line before confirming this sales order.",
            ));
        }
        prepared.target = "confirmed".into();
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

async fn prepare_finish(
    c: &dyn OperationClient,
    scope: &Scope,
    v: &Value,
    lock: bool,
) -> bilibi_agent_api::Result<(i64, String, Record)> {
    let company = prepare::integer(v, "company_id")?;
    crate::authorize(c, scope, company, LOAD).await?;
    crate::authorize(c, scope, company, MANAGE).await?;
    if !lock {
        bilibi_company::preview_writable_company(c, company, "company_id")?;
    }
    bilibi_company::require_writable(c, scope, company, lock)
        .await
        .map_err(writable)?;
    let kind = kind_of(v)?.to_owned();
    let old = crate::plan_refs::resolve_document(c, scope.tenant(), company, &kind, v).await?;
    if prepare::integer(v, "revision")? != old.revision {
        return Err(bilibi_agent_api::record_changed(old.revision));
    }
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
    Ok((company, kind, old))
}

async fn finish_record(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    v: &Value,
) -> bilibi_agent_api::Result<Value> {
    let (company, kind, old) = prepare_finish(tx.sql(), scope, v, true).await?;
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

struct ExternalFinish;

impl WriteHandler for ExternalFinish {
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
        Box::pin(async move {
            let (_, _, record) = prepare_finish(c, s, v, false).await?;
            Ok(json!({
                "id": record.id,
                "number": record.code,
                "status": "finished",
                "external_source": record.external_source,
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
        Box::pin(async move { Ok(finish_record(tx, s, v).await?.into()) })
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
            operations: &[Operation {
                key: FINISH,
                title: "Finish a loaded order or delivery",
                summary: "Mark a sales order or delivery order that was loaded from another system as finished. Does not publish the events that make Finance prepare an invoice or Factory move stock.",
                keywords: &["sales", "order", "delivery", "external", "finished"],
                capability: LOAD,
                input: input_schema,
                output: output_schema,
                handler: Handler::SafeWrite(&ExternalFinish),
                channels: Channels::Every,
                step_up: &[],
            }],
            guides: &[Guide {
                key: "commerce.sales.external",
                title: "External source sales loads",
                summary: "Load open sales orders and delivery orders from another system with external_source, external_reference, and external_on, and finish them with commerce.sales.external.finish.",
                keywords: &[
                    "commerce",
                    "sales",
                    "order",
                    "delivery",
                    "external",
                    "external_source",
                    "load",
                    "finish",
                    "finished",
                ],
                capability: MANAGE,
                body: EXTERNAL_GUIDE,
            }],
        },
    )
}
