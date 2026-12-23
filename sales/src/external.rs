//! Sales orders and delivery orders loaded from another system.
//!
//! The loader sets the source mark through an in-code write port. No screen
//! sets that mark or Finished, so those are not agent operations. While the
//! mark is present the other system is the master: status changes, release,
//! cancel, invoicing and new delivery orders are refused, and finishing the
//! record publishes none of the events Finance or Factory follow.
use crate::{operations, prepare, store, Record, MANAGE, MODULE};
use bilibi_agent_api::{Error, OperationClient};
use bilibi_database::MutationTransaction;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_ports::{answer, PortFuture, PortWriter, WritePort, WRITE_PORTS};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

const MASTER: &str = "This record was loaded from another system, which is the master. It cannot change status, be released, be cancelled, be invoiced, or gain a delivery order here.";
const ORDER_PORT: &str = "commerce/sales.loaded_order";
const DELIVERY_PORT: &str = "commerce/sales.loaded_delivery";
const FINISH_PORT: &str = "commerce/sales.finish_loaded";

tokio::task_local! {
    static DOOR: ();
}

fn door_open() -> bool {
    DOOR.try_with(|_| ()).is_ok()
}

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

pub(crate) fn refuse_quotation_order(v: &Value) -> bilibi_agent_api::Result<()> {
    if door_open() {
        let field = if v["quotation_id"].as_i64().is_some() {
            "quotation_id"
        } else {
            "quotation_number"
        };
        return Err(bilibi_agent_api::invalid(
            field,
            "A loaded sales order cannot be created from a quotation.",
        ));
    }
    refuse_fields(v, "an order created from a quotation")
}

/// Reads the loader mark. Outside the in-code load door, absent fields mean an
/// ordinary create and any present field is refused; inside it, all three are
/// required.
pub(crate) fn read_mark(v: &Value) -> bilibi_agent_api::Result<Option<Mark>> {
    let any = present(v, "external_source")
        || present(v, "external_reference")
        || present(v, "external_on");
    if !any && !door_open() {
        return Ok(None);
    }
    if !door_open() {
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
/// that carries a mark of its own, and a marked delivery needs a marked order.
/// `status: confirmed` is accepted on an order create with a mark and at least
/// one line, and publishes no confirmation event.
pub(crate) fn apply_create(
    v: &Value,
    kind: &str,
    order_marked: bool,
    prepared: &mut prepare::Prepared,
) -> bilibi_agent_api::Result<()> {
    if !matches!(kind, "order" | "delivery") {
        return Ok(());
    }
    let mark = read_mark(v)?;
    if order_marked && mark.is_none() {
        return Err(master("order_id"));
    }
    if kind == "delivery" && mark.is_some() && !order_marked {
        return Err(bilibi_agent_api::invalid(
            "order_id",
            "A delivery loaded from another system needs a sales order that was loaded too.",
        ));
    }
    if kind == "delivery" && present(v, "status") {
        return Err(bilibi_agent_api::invalid(
            "status",
            "A delivery is saved as a draft. The data load finishes it.",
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
) -> bilibi_agent_api::Result<(i64, String, Record)> {
    if !door_open() {
        return Err(bilibi_agent_api::invalid(
            "status",
            "Only the data load can finish a record loaded from another system.",
        ));
    }
    let company = prepare::integer(v, "company_id")?;
    crate::authorize(c, scope, company, MANAGE).await?;
    bilibi_company::require_writable(c, scope, company, true)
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
    let (company, kind, old) = prepare_finish(tx.sql(), scope, v).await?;
    let facts = old.facts.clone();
    let shipping = old.shipping.clone();
    let custom_fields = old.custom_fields.clone();
    let record = store::apply(
        tx,
        scope,
        company,
        &kind,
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

fn operation_answer(result: bilibi_agent_api::Result<Value>) -> bilibi_database::Result<Value> {
    match result {
        Ok(value) => answer(&value),
        Err(Error::InvalidInput(fields)) => {
            let refused: Vec<Value> = fields
                .into_iter()
                .flat_map(|(field, messages)| {
                    messages
                        .into_iter()
                        .map(move |message| json!({"field": field.clone(), "message": message}))
                })
                .collect();
            answer(&json!({"refused": refused}))
        }
        Err(Error::Forbidden) => Err(bilibi_database::Error::Forbidden),
        Err(Error::NotFound) => Err(bilibi_database::Error::NotFound),
        Err(Error::Backend(error)) => Err(error),
        Err(_) => Err(bilibi_database::Error::Internal),
    }
}

struct LoadedOrder;
impl PortWriter for LoadedOrder {
    fn write<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        body: Value,
    ) -> PortFuture<'a> {
        Box::pin(async move {
            DOOR.scope((), async move {
                operation_answer(operations::commit_write("order.create", tx, scope, &body).await)
            })
            .await
        })
    }
}
inventory::submit! {
    Contribution::new(
        WRITE_PORTS,
        ORDER_PORT,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &WritePort { writer: &LoadedOrder },
    )
}

struct LoadedDelivery;
impl PortWriter for LoadedDelivery {
    fn write<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        body: Value,
    ) -> PortFuture<'a> {
        Box::pin(async move {
            DOOR.scope((), async move {
                operation_answer(
                    operations::commit_write("delivery.create", tx, scope, &body).await,
                )
            })
            .await
        })
    }
}
inventory::submit! {
    Contribution::new(
        WRITE_PORTS,
        DELIVERY_PORT,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &WritePort { writer: &LoadedDelivery },
    )
}

struct FinishLoaded;
impl PortWriter for FinishLoaded {
    fn write<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        scope: &'a Scope,
        body: Value,
    ) -> PortFuture<'a> {
        Box::pin(async move {
            DOOR.scope((), async move {
                operation_answer(finish_record(tx, scope, &body).await)
            })
            .await
        })
    }
}
inventory::submit! {
    Contribution::new(
        WRITE_PORTS,
        FINISH_PORT,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &WritePort { writer: &FinishLoaded },
    )
}
