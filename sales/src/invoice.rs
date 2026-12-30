//! Company setting, safe write, and cross-domain event handoff for requesting
//! a Finance draft invoice from a quotation or sales order.
//!
//! Finance receivables owns the invoice. Committing `commerce.sales.document.invoice`
//! records `commerce/sales.invoice_requested` v2 inside the same transaction.
//! Subscribers to `finance/receivables.invoice_draft_created` v1 and
//! `finance/receivables.invoice_draft_failed` v1 link the created Finance draft
//! or record a refusal so the action can be tried again. Boot allows those
//! subscriptions when Finance is not mounted (ADR 46).
use crate::{operations::services, prepare::integer, store, tax, MANAGE, MODULE, SETTINGS_MANAGE};
use bilibi_agent_api::{
    Channels, Definitions, Error, Handler, Operation, OperationClient, OperationFuture, Result,
    WriteHandler, DEFINITIONS,
};
use bilibi_authz::SystemScope;
use bilibi_database::{Change, MutationTransaction};
use bilibi_events::{
    Event, NewEvent, On, Subscribe, Subscriber, SubscriberFuture, EVENTS, SUBSCRIBERS,
};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_party_ids::OrganisationId;
use bilibi_settings::{
    Definition, Editor, ScopeKind, Setting, Target, ValueType, DEFINITIONS as SETTINGS,
};
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};

mod receiver;
pub(crate) use receiver::accepts_requests;

pub(crate) const SETTING: &str = "commerce.sales.invoice_from_document";
pub(crate) const OPERATION: &str = "commerce.sales.document.invoice";
pub(crate) const INVOICE_REQUESTED: &str = "commerce/sales.invoice_requested";
pub(crate) const INVOICE_DRAFT_CREATED: &str = "finance/receivables.invoice_draft_created";
pub(crate) const INVOICE_DRAFT_FAILED: &str = "finance/receivables.invoice_draft_failed";
pub(crate) const FINANCE_RECEIVER: &str = "finance/receivables.invoice_requests";
pub(crate) const NOTIFY_CHANNEL: &str = "commerce_sales_invoice";
const HISTORY_NOTE: &str = "Draft invoice requested";

pub(crate) fn receiver_mounted() -> bool {
    services().is_ok_and(|svc| {
        svc.events.event_version(INVOICE_DRAFT_CREATED) == Some(1)
            && svc.events.subscribers().any(|key| key == FINANCE_RECEIVER)
    })
}

pub(crate) fn matches_notification(payload: &str, tenant: i64, doc_id: i64) -> bool {
    let mut parts = payload.split(':');
    let parsed_tenant = parts.next().and_then(|s| s.parse::<i64>().ok());
    let _company = parts.next();
    let parsed_id = parts.next().and_then(|s| s.parse::<i64>().ok());
    parsed_tenant == Some(tenant) && parsed_id == Some(doc_id)
}

fn default_allowed() -> Value {
    Value::Bool(true)
}

static INVOICE_FROM_DOCUMENT: Setting = Definition {
    value_type: ValueType::Boolean,
    scopes: &[ScopeKind::Company],
    default: default_allowed,
    nullable: false,
    encrypted: false,
    minimum: None,
    maximum: None,
    validator: None,
    editor: Some(Editor {
        group: "Commerce",
        label: "Create invoice drafts from quotations and sales orders",
        help: "Show the Create draft invoice action on quotations and sales orders.",
        capability: Some(SETTINGS_MANAGE),
        reveal_duration_ms: 5_000,
    }),
}
.manage_capability(SETTINGS_MANAGE);

inventory::submit! {
    Contribution::new(
        SETTINGS,
        SETTING,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &INVOICE_FROM_DOCUMENT,
    )
}
inventory::submit! {
    Contribution::new(
        EVENTS,
        INVOICE_REQUESTED,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &bilibi_events::EventType { version: 2 },
    )
}
inventory::submit! {
    Contribution::new(
        SUBSCRIBERS,
        "commerce/sales.invoice_draft_created",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Subscriber {
            events: &[On { event: INVOICE_DRAFT_CREATED, versions: &[1] }],
            handler: &InvoiceDraftCreated,
        },
    )
}
inventory::submit! {
    Contribution::new(
        SUBSCRIBERS,
        "commerce/sales.invoice_draft_failed",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Subscriber {
            events: &[On { event: INVOICE_DRAFT_FAILED, versions: &[1] }],
            handler: &InvoiceDraftFailed,
        },
    )
}

struct InvoiceDraftCreated;
impl Subscribe for InvoiceDraftCreated {
    fn handle<'a>(
        &'a self,
        tx: &'a tokio_postgres::Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move { link_draft(tx, scope.tenant(), event).await })
    }
}

struct InvoiceDraftFailed;
impl Subscribe for InvoiceDraftFailed {
    fn handle<'a>(
        &'a self,
        tx: &'a tokio_postgres::Transaction<'_>,
        scope: &'a SystemScope,
        event: &'a Event,
    ) -> SubscriberFuture<'a> {
        Box::pin(async move { note_failure(tx, scope.tenant(), event).await })
    }
}

fn source_kind(raw: &str) -> Option<&'static str> {
    match raw {
        "quotation" | "commerce/quotation" => Some("quotation"),
        "order" | "commerce/sales_order" | "sales_order" => Some("order"),
        _ => None,
    }
}

// Both pages can be watching the same outstanding request.
async fn notify_sale(
    tx: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    company: i64,
    source: i64,
) -> bilibi_database::Result<()> {
    tx.query(
        "SELECT pg_notify($4, concat_ws(':',i.tenant_id,i.company_id,i.id))
         FROM commerce_sales_documents d JOIN commerce_sales_documents i
           ON i.tenant_id=d.tenant_id AND i.company_id=d.company_id
           AND (i.id=d.id OR i.id=d.quotation_id OR i.quotation_id=d.id)
         WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$3",
        &[&tenant, &company, &source, &NOTIFY_CHANNEL],
    )
    .await?;
    Ok(())
}

async fn link_draft(
    tx: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    event: &Event,
) -> bilibi_database::Result<Vec<Change>> {
    let company = event.payload.get("company_id").and_then(Value::as_i64);
    let source = event.payload.get("source_id").and_then(Value::as_i64);
    let document = event.payload.get("document_id").and_then(Value::as_i64);
    let kind = event
        .payload
        .get("source_kind")
        .and_then(Value::as_str)
        .and_then(source_kind);
    let (Some(company), Some(source), Some(document), Some(kind)) =
        (company, source, document, kind)
    else {
        return Ok(Vec::new());
    };
    if company < 1 || source < 1 || document < 1 {
        return Ok(Vec::new());
    }
    let updated = tx
        .query_opt(
            "UPDATE commerce_sales_documents SET invoice_draft=true, invoice_document_id=$4, invoice_failure=NULL WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind=$5 AND (invoice_document_id IS NULL OR invoice_document_id=$4) RETURNING id",
            &[&tenant, &company, &source, &document, &kind],
        )
        .await?;
    let Some(row) = updated else {
        return Ok(Vec::new());
    };
    let id: i64 = row
        .try_get(0)
        .map_err(|_| bilibi_database::Error::Internal)?;
    notify_sale(tx, tenant, company, source).await?;
    Ok(vec![Change {
        kind: format!("commerce.sales.{kind}"),
        id,
        old: json!({"invoice_document_id": null}),
        new: json!({"invoice_draft": true, "invoice_document_id": document}),
    }])
}

pub(crate) async fn allowed(c: &dyn OperationClient, scope: &Scope, company: i64) -> Result<bool> {
    let id = OrganisationId::new(company).map_err(|_| Error::NotFound)?;
    let resolved = services()?
        .settings
        .get(c, scope, Target::Company(id), SETTING)
        .await?;
    Ok(resolved.value.as_bool().unwrap_or(true))
}

async fn note_failure(
    tx: &tokio_postgres::Transaction<'_>,
    tenant: i64,
    event: &Event,
) -> bilibi_database::Result<Vec<Change>> {
    let company = event.payload.get("company_id").and_then(Value::as_i64);
    let source = event.payload.get("source_id").and_then(Value::as_i64);
    let kind = event
        .payload
        .get("source_kind")
        .and_then(Value::as_str)
        .and_then(source_kind);
    let reason = event
        .payload
        .get("reason")
        .and_then(Value::as_str)
        .unwrap_or("failed");
    let reason: String = reason.chars().take(200).collect();
    let (Some(company), Some(source), Some(kind)) = (company, source, kind) else {
        return Ok(Vec::new());
    };
    if company < 1 || source < 1 || reason.is_empty() {
        return Ok(Vec::new());
    }
    let updated = tx
        .query_opt(
            "UPDATE commerce_sales_documents SET invoice_draft=false, invoice_terms=NULL, invoice_failure=$4 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind=$5 AND invoice_document_id IS NULL RETURNING id",
            &[&tenant, &company, &source, &reason, &kind],
        )
        .await?;
    let Some(row) = updated else {
        return Ok(Vec::new());
    };
    let id: i64 = row
        .try_get(0)
        .map_err(|_| bilibi_database::Error::Internal)?;
    notify_sale(tx, tenant, company, source).await?;
    Ok(vec![Change {
        kind: format!("commerce.sales.{kind}"),
        id,
        old: json!({"invoice_draft": true}),
        new: json!({"invoice_draft": false, "invoice_failure": reason}),
    }])
}

/// Human-readable message for a stored Finance refusal code. The raw code is never rendered.
fn failure_message(reason: &str) -> &'static str {
    match reason {
        "partial_delivery" => {
            "Check the existing delivery invoice in Receivables before billing the balance."
        }
        "book_missing" => "Ask your accountant to open the company book in Finance.",
        "receivables_setup_missing" => {
            "Ask your accountant to set the default accounts in Receivables settings."
        }
        "invoice_series_missing" => {
            "Ask your accountant to add an invoice numbering series in Receivables settings."
        }
        "customer_missing" => "Ask your accountant to check this customer in Receivables.",
        "tax_code_missing" => "Ask your accountant to check the tax codes on this sale.",
        "invoice_currency" => {
            "Ask your accountant to check the currency and exchange rate for this sale."
        }
        "actor_refused" => {
            "Ask your administrator to check invoice creation permissions in Finance."
        }
        "company_archived" => "Ask the company owner to reactivate this company before invoicing.",
        "company_not_found" => "Ask your administrator to check this company in Finance.",
        "invoice_request_refused" => {
            "Ask your accountant to check the customer and line amounts against this sale."
        }
        _ => "Ask your administrator to check the failed invoice request in Jobs.",
    }
}

#[derive(Default)]
pub(crate) struct InvoiceLink {
    pub requested: bool,
    pub document_id: Option<i64>,
    pub notice: Option<String>,
    pub blocked: bool,
}

pub(crate) async fn link(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
) -> Result<InvoiceLink> {
    // The commit holds the company write lock. A pending request on either
    // side of a conversion reserves the sale even before Finance replies.
    let row = c
        .query_opt(
            "SELECT i.invoice_draft, i.invoice_document_id, i.invoice_failure, \
                    i.invoice_terms, d.facts, i.id=d.id, i.kind, \
                    CASE WHEN i.invoice_draft AND i.invoice_document_id IS NULL THEN NOT EXISTS ( \
                        SELECT 1 FROM commerce_sales_history h WHERE h.tenant_id=i.tenant_id \
                        AND h.company_id=i.company_id AND h.document_id=i.id AND h.reason=$4 \
                        AND h.recorded_at > (now() AT TIME ZONE 'UTC') - interval '30 seconds') ELSE false END \
             FROM commerce_sales_documents d \
             JOIN commerce_sales_documents i ON i.tenant_id=d.tenant_id AND i.company_id=d.company_id \
               AND (i.id=d.id OR i.id=d.quotation_id OR i.quotation_id=d.id) \
             WHERE d.tenant_id=$1 AND d.company_id=$2 AND d.id=$3 \
             ORDER BY (i.invoice_document_id IS NOT NULL) DESC, i.invoice_draft DESC, \
                      (i.invoice_failure IS NOT NULL) DESC, \
                      CASE WHEN i.invoice_failure IS NOT NULL THEN \
                          (SELECT max(h.id) FROM commerce_sales_history h \
                           WHERE h.tenant_id=i.tenant_id AND h.company_id=i.company_id \
                             AND h.document_id=i.id AND h.reason=$4) \
                      END DESC NULLS LAST, (i.id=d.id) DESC LIMIT 1",
            &[&tenant, &company, &id, &HISTORY_NOTE],
        )
        .await?;
    let Some(row) = row else {
        return Ok(InvoiceLink::default());
    };
    let requested: bool = row.try_get(0).map_err(bilibi_database::Error::from)?;
    let document_id: Option<i64> = row.try_get(1).map_err(bilibi_database::Error::from)?;
    if requested || document_id.is_some() {
        let terms: Option<Value> = row.try_get(3).map_err(bilibi_database::Error::from)?;
        let facts: Value = row.try_get(4).map_err(bilibi_database::Error::from)?;
        let own: bool = row.try_get(5).map_err(bilibi_database::Error::from)?;
        let source: &str = row.try_get(6).map_err(bilibi_database::Error::from)?;
        let notice = match terms.filter(|terms| terms["lines"].is_array()) {
            None if !own => Some(format!(
                "Check the original invoice on the {source} before billing this sale."
            )),
            None => None,
            Some(terms) => {
                let differences = differing_terms(terms, finance_terms(&facts));
                (!differences.is_empty()).then(|| {
                    let next = if document_id.is_none() {
                        "Wait for the invoice request to finish."
                    } else if source == "order" && !own {
                        "Open the sales order to review its invoice."
                    } else if source == "quotation" && own {
                        "Review the original invoice in Receivables."
                    } else {
                        "Credit the original invoice, then invoice the sales order in Receivables."
                    };
                    format!("Invoice mismatch: {}. {next}", differences.join(", "))
                })
            }
        };
        if notice.is_some() {
            return Ok(InvoiceLink {
                blocked: true,
                requested: document_id.is_none(),
                document_id: if own { document_id } else { None },
                notice,
            });
        }
    }
    let delayed: bool = row.try_get(7).map_err(bilibi_database::Error::from)?;
    let failure: Option<String> = row.try_get(2).map_err(bilibi_database::Error::from)?;
    Ok(InvoiceLink {
        requested: requested || document_id.is_some(),
        document_id,
        notice: failure
            .filter(|_| !requested && document_id.is_none())
            .map(|reason| failure_message(&reason).to_owned())
            .or_else(|| {
                delayed.then(|| {
                    "Ask your administrator to check the unanswered invoice request in Jobs.".into()
                })
            }),
        blocked: false,
    })
}

/// Maps a stored Commerce line to the Finance `commerce/sales.invoice_requested`
/// payload. Blank or `NONE` tax codes emit `null` for both `tax_code` and
/// `tax_rate` so Finance creates an untaxed line instead of rejecting a `0`
/// rate without a matching active Finance tax code.
fn event_line(line: &Value) -> Value {
    let raw_code = line.get("tax_code").and_then(Value::as_str);
    let (tax_code, tax_rate) = if tax::code_key(raw_code).is_none() {
        (Value::Null, Value::Null)
    } else {
        (
            line.get("tax_code").cloned().unwrap_or(Value::Null),
            line.get("tax_rate").cloned().unwrap_or(Value::Null),
        )
    };
    json!({
        "description": line.get("description").cloned().unwrap_or(Value::Null),
        "quantity": line.get("quantity").cloned().unwrap_or(Value::Null),
        "unit_price": line.get("unit_price").cloned().unwrap_or(Value::Null),
        "price_includes_tax": line.get("price_includes_tax").and_then(Value::as_bool).unwrap_or(false),
        "tax_code": tax_code,
        "tax_rate": tax_rate,
        "subtotal": line.get("subtotal").cloned().unwrap_or(Value::Null),
        "tax_total": line.get("tax_total").cloned().unwrap_or(Value::Null),
        "total": line.get("total").cloned().unwrap_or(Value::Null),
    })
}

fn finance_terms(document: &Value) -> Value {
    let lines: Vec<Value> = document["lines"]
        .as_array()
        .into_iter()
        .flatten()
        .map(event_line)
        .collect();
    json!({
        "customer_kind": document["customer_kind"],
        "customer_id": document["customer_id"],
        "currency_code": document["currency_code"],
        "prices_include_tax": document["prices_include_tax"].as_bool().unwrap_or(false),
        "subtotal": document["subtotal"],
        "tax_total": document["tax_total"],
        "total": document["total"],
        "lines": lines,
    })
}

fn normalize_amounts(value: &mut Value, fields: &[&str]) {
    for field in fields {
        let amount = &mut value[*field];
        let decimal = match amount {
            Value::String(text) => Decimal::from_str_exact(text.trim()),
            Value::Number(number) => Decimal::from_str_exact(&number.to_string()),
            _ => continue,
        };
        if let Ok(decimal) = decimal {
            *amount = json!(decimal.normalize().to_string());
        }
    }
}

fn differing_terms(mut frozen: Value, mut current: Value) -> Vec<&'static str> {
    for terms in [&mut frozen, &mut current] {
        normalize_amounts(terms, &["subtotal", "tax_total", "total"]);
        if let Some(lines) = terms["lines"].as_array_mut() {
            for line in lines {
                normalize_amounts(
                    line,
                    &[
                        "quantity",
                        "unit_price",
                        "tax_rate",
                        "subtotal",
                        "tax_total",
                        "total",
                    ],
                );
                line["tax_code"] = json!(tax::code_key(line["tax_code"].as_str()));
            }
        }
    }
    [
        ("customer", &["customer_kind", "customer_id"][..]),
        ("currency", &["currency_code"]),
        ("subtotal", &["subtotal"]),
        ("tax", &["prices_include_tax", "tax_total"]),
        ("total", &["total"]),
        ("lines", &["lines"]),
    ]
    .into_iter()
    .filter_map(|(label, fields)| {
        fields
            .iter()
            .any(|field| frozen[*field] != current[*field])
            .then_some(label)
    })
    .collect()
}

struct Invoice;
impl WriteHandler for Invoice {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn preview<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move { Ok(prepare(c, s, v, false).await?.into()) })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let review = prepare(tx.sql(), s, v, true).await?;
            if review["invoice"]["requested"] == true {
                return Ok(review.into());
            }
            let company = integer(v, "company_id")?;
            let id = integer(v, "id")?;
            let revision = integer(v, "revision")?;
            let kind = review["kind"].as_str().unwrap_or("order").to_owned();
            let subject = format!("{kind}:{id}");
            let event_key = format!("invoice:{kind}:{id}:{revision}");
            let status = review["status"].as_str().unwrap_or("draft").to_owned();
            let user = s.user();
            let impersonator = s.impersonator().map(|operator| operator.user());
            let reason = HISTORY_NOTE.to_owned();
            // Freeze the exact values sent to Finance before either draft can change.
            let terms = finance_terms(&review);
            let mut payload = terms.clone();
            payload["company_id"] = json!(company);
            payload["id"] = json!(id);
            payload["kind"] = json!(kind);
            let tenant = s.tenant();
            tx.mutate(move |sql| {
                Box::pin(async move {
                    let updated = sql
                        .query_opt(
                            "UPDATE commerce_sales_documents SET invoice_draft=true, invoice_failure=NULL, invoice_terms=$6, revision=revision+1 WHERE tenant_id=$1 AND company_id=$2 AND id=$3 AND kind=$5 AND revision=$4 AND invoice_draft=false RETURNING id",
                            &[&tenant, &company, &id, &revision, &kind, &terms],
                        )
                        .await?;
                    let Some(updated) = updated else {
                        return Err(bilibi_database::Error::Conflict);
                    };
                    let saved: i64 = updated.try_get(0)?;
                    let history = sql
                        .query_one(
                            "INSERT INTO commerce_sales_history(tenant_id,company_id,document_id,from_status,to_status,user_id,impersonator_id,reason) VALUES($1,$2,$3,$4,$5,$6,$7,$8) RETURNING id",
                            &[
                                &tenant,
                                &company,
                                &id,
                                &status,
                                &status,
                                &user,
                                &impersonator,
                                &reason,
                            ],
                        )
                        .await?;
                    let history_id: i64 = history.try_get(0)?;
                    Ok((
                        (),
                        vec![
                            Change {
                                kind: format!("commerce.sales.{kind}"),
                                id: saved,
                                old: json!({"invoice_draft": false}),
                                new: json!({"invoice_draft": true, "invoice_document_id": null, "invoice_terms": terms}),
                            },
                            Change {
                                kind: "commerce.sales.history".into(),
                                id: history_id,
                                old: json!({}),
                                new: json!({
                                    "document_id": id,
                                    "from_status": status,
                                    "to_status": status,
                                    "reason": reason,
                                    "user_id": user,
                                    "impersonator_id": impersonator
                                }),
                            },
                        ],
                    ))
                })
            })
            .await?;
            services()?
                .events
                .record(
                    tx,
                    NewEvent {
                        name: INVOICE_REQUESTED,
                        subject: &subject,
                        key: &event_key,
                        payload,
                    },
                )
                .await?;
            let mut saved = review;
            saved["invoice"]["requested"] = json!(true);
            saved["invoice"]["status"] = json!("requested");
            saved["invoice"]["notice"] = Value::Null;
            Ok(saved.into())
        })
    }
}

async fn prepare(c: &dyn OperationClient, s: &Scope, v: &Value, lock: bool) -> Result<Value> {
    let company = integer(v, "company_id")?;
    crate::authorize(c, s, company, MANAGE).await?;
    bilibi_company::require_writable(c, s, company, lock)
        .await
        .map_err(|e| match e {
            bilibi_company::WriteError::Archived => bilibi_agent_api::invalid(
                "company_id",
                "This company is archived; nothing in it can change.",
            ),
            bilibi_company::WriteError::NotFound => Error::NotFound,
            bilibi_company::WriteError::Access(error) => error.into(),
            _ => bilibi_database::Error::Internal.into(),
        })?;
    let id = integer(v, "id")?;
    let kind = match v.get("kind").and_then(Value::as_str) {
        Some("quotation") => "quotation",
        Some("order") => "order",
        _ => return Err(Error::NotFound),
    };
    let record = store::get(c, s.tenant(), company, kind, id)
        .await?
        .ok_or(Error::NotFound)?;
    // A loaded or finished record is refused before the Finance installation
    // check, so the page says the other system is the master.
    if crate::external::is_marked(&record) || record.status == "finished" {
        return Err(crate::external::master("status"));
    }
    if record.undone_return_id.is_some() {
        return Err(bilibi_agent_api::invalid(
            "status",
            "Cannot create a draft invoice from an undone counter sale.",
        ));
    }
    if !receiver_mounted() {
        return Err(bilibi_agent_api::invalid(
            "company_id",
            "Finance Receivables is not installed, so a draft invoice cannot be created.",
        ));
    }
    if !accepts_requests() {
        return Err(bilibi_agent_api::invalid(
            "company_id",
            "Ask your administrator to update Finance Receivables before creating a draft invoice.",
        ));
    }
    if !allowed(c, s, company).await? {
        return Err(bilibi_agent_api::invalid(
            "company_id",
            "Creating invoice drafts from quotations and sales orders is switched off for this company.",
        ));
    }
    if integer(v, "revision")? != record.revision {
        return Err(bilibi_database::Error::Conflict.into());
    }
    if matches!(record.status.as_str(), "rejected" | "expired" | "cancelled") {
        return Err(bilibi_agent_api::invalid(
            "status",
            "Cannot create a draft invoice from a rejected, expired, or cancelled document.",
        ));
    }
    let lines = record
        .facts
        .get("lines")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if lines.is_empty() {
        return Err(bilibi_agent_api::invalid(
            "lines",
            "Add at least one line before creating a draft invoice.",
        ));
    }
    let customer_id = record.facts.get("customer_id").and_then(Value::as_i64);
    if customer_id.is_none_or(|id| id < 1) {
        return Err(bilibi_agent_api::invalid(
            "customer_code",
            "Choose a valid customer before creating a draft invoice.",
        ));
    }
    let InvoiceLink {
        requested,
        document_id,
        notice,
        blocked,
    } = link(c, s.tenant(), company, id).await?;
    if let Some(message) = notice.as_deref().filter(|_| blocked) {
        return Err(bilibi_agent_api::invalid("id", message));
    }
    let copied: Vec<Value> = lines
        .iter()
        .map(|line| {
            json!({
                "description": line.get("description").cloned().unwrap_or(Value::Null),
                "quantity": line.get("quantity").cloned().unwrap_or(Value::Null),
                "unit": line.get("unit").cloned().unwrap_or(Value::Null),
                "unit_price": line.get("unit_price").cloned().unwrap_or(Value::Null),
                "price_includes_tax": line.get("price_includes_tax").and_then(Value::as_bool).unwrap_or(false),
                "tax_code": line.get("tax_code").cloned().unwrap_or(Value::Null),
                "tax_rate": line.get("tax_rate").cloned().unwrap_or(Value::Null),
                "subtotal": line.get("subtotal").cloned().unwrap_or(Value::Null),
                "tax_total": line.get("tax_total").cloned().unwrap_or(Value::Null),
                "total": line.get("total").cloned().unwrap_or(Value::Null),
            })
        })
        .collect();
    let path = document_id.map(|document| format!("/finance/receivables/invoices/{document}"));
    Ok(json!({
        "company_id": company,
        "kind": kind,
        "id": record.id,
        "code": record.code,
        "status": record.status,
        "revision": record.revision,
        "customer_kind": record.facts.get("customer_kind").cloned().unwrap_or(Value::Null),
        "customer_id": customer_id,
        "customer_code": record.facts.get("customer_code").cloned().unwrap_or(Value::Null),
        "currency_code": record.facts.get("currency_code").cloned().unwrap_or(Value::Null),
        "prices_include_tax": record.facts.get("prices_include_tax").and_then(Value::as_bool).unwrap_or(false),
        "subtotal": record.facts.get("subtotal").cloned().unwrap_or(Value::Null),
        "tax_total": record.facts.get("tax_total").cloned().unwrap_or(Value::Null),
        "total": record.facts.get("total").cloned().unwrap_or(Value::Null),
        "lines": copied,
        "source": {"kind": kind, "id": record.id, "code": record.code},
        "invoice": {
            "status": if document_id.is_some() {"linked"} else if requested {"requested"} else {"available"},
            "requested": requested,
            "document_id": document_id,
            "path": path,
            "notice": notice,
        }
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invoice_terms_distinguish_tax_and_billed_lines_at_the_same_gross_total() {
        let order = json!({
            "customer_kind": "company", "customer_id": 42, "currency_code": "MYR",
            "prices_include_tax": true, "subtotal": "100.00", "tax_total": "10.00", "total": "110.00",
            "lines": [{
                "description": "Part", "quantity": "1", "unit_price": "110.00",
                "price_includes_tax": true, "tax_code": "SST10", "tax_rate": "10.00",
                "subtotal": "100.00", "tax_total": "10.00", "total": "110.00",
            }],
        });
        let mut quotation = order.clone();
        quotation["total"] = json!("110");
        quotation["lines"][0]["quantity"] = json!("1.00");
        quotation["lines"][0]["tax_code"] = json!(" sst10 ");
        quotation["lines"][0]["tax_rate"] = json!("10");
        let order_terms = finance_terms(&order);
        assert!(differing_terms(order_terms.clone(), finance_terms(&quotation)).is_empty());

        quotation["lines"][0]["description"] = json!("Other part");
        assert_eq!(
            differing_terms(order_terms.clone(), finance_terms(&quotation)),
            vec!["lines"]
        );
        quotation["lines"][0]["description"] = json!("Part");
        quotation["lines"][0]["tax_code"] = json!("OTHER10");
        assert_eq!(
            differing_terms(order_terms.clone(), finance_terms(&quotation)),
            vec!["lines"]
        );

        quotation["subtotal"] = json!("110.00");
        quotation["tax_total"] = json!("0.00");
        quotation["lines"][0]["tax_code"] = json!("NONE");
        quotation["lines"][0]["tax_rate"] = json!("0");
        quotation["lines"][0]["subtotal"] = json!("110.00");
        quotation["lines"][0]["tax_total"] = json!("0");
        let quotation_terms = finance_terms(&quotation);
        assert_eq!(
            differing_terms(quotation_terms.clone(), order_terms.clone()),
            vec!["subtotal", "tax", "lines"]
        );
        assert_eq!(
            differing_terms(order_terms, quotation_terms),
            vec!["subtotal", "tax", "lines"]
        );
    }
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "commerce/sales.invoice",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Definitions { operations: &[Operation {
            key: OPERATION,
            title: "Create draft invoice",
            summary: "Create a draft invoice in Finance from a quotation or sales order.",
            keywords: &["sales", "commerce", "quotation", "order", "invoice"],
            capability: MANAGE,
            input: || json!({"type":"object","required":["company_id","id","revision","kind"],"properties":{
                "company_id":{"type":"integer","minimum":1},
                "id":{"type":"integer","minimum":1},
                "revision":{"type":"integer","minimum":1},
                "kind":{"type":"string","enum":["quotation","order"]}
            }}),
            output: || json!({"type":"object"}),
            handler: Handler::SafeWrite(&Invoice),
            channels: Channels::Every,
            step_up: &[],
        }], guides: &[] },
    )
}
