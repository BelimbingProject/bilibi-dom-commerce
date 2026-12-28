pub(crate) mod counter_undo;

use crate::{custom, plan_refs, prepare, records, shipping, store, CONFIRM, MANAGE, MODULE};
use bilibi_agent_api::{
    Channels, CreatedRecord, Definitions, Error, Handler, Operation, OperationClient,
    OperationFuture, PlanReferences, WriteHandler, DEFINITIONS,
};
use bilibi_custom_fields::CustomFields;
use bilibi_database::MutationTransaction;
use bilibi_events::{Events, NewEvent};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_records::Records;
use bilibi_tenancy::{PartyProofs, Scope};
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

pub(crate) const ORDER_CREATED: &str = "commerce/sales.order_created";
pub(crate) const ORDER_TRANSITIONED: &str = "commerce/sales.order_transitioned";
pub(crate) const DELIVERED: &str = "commerce/sales.delivery_delivered";
pub(crate) const CONFIRMED: &str = "commerce/sales.order_confirmed";
pub(crate) const STATUS_CHANGED: &str = "commerce/sales.order_status_changed";
pub(crate) const RETURN_RECEIVED: &str = "commerce/sales.return_received";

pub(crate) struct Services {
    pub(crate) events: Arc<Events>,
    pub(crate) records: Arc<Records>,
    pub(crate) parties: Arc<PartyProofs>,
    pub(crate) currencies: Arc<bilibi_currency::Currencies>,
    pub(crate) products: Arc<bilibi_product::Products>,
    pub(crate) custom_fields: Arc<CustomFields>,
    pub(crate) queue: Arc<bilibi_queue::Queue>,
    pub(crate) templates: Arc<bilibi_templates::Templates>,
    pub(crate) settings: Arc<bilibi_settings::Settings>,
    pub(crate) ports: Arc<bilibi_ports::Ports>,
}
static SERVICES: OnceLock<Services> = OnceLock::new();
pub(crate) fn services() -> bilibi_agent_api::Result<&'static Services> {
    SERVICES
        .get()
        .ok_or(bilibi_database::Error::Internal.into())
}
#[allow(clippy::too_many_arguments)]
pub(crate) fn bind(
    events: Arc<Events>,
    records: Arc<Records>,
    parties: Arc<PartyProofs>,
    currencies: Arc<bilibi_currency::Currencies>,
    products: Arc<bilibi_product::Products>,
    custom_fields: Arc<CustomFields>,
    queue: Arc<bilibi_queue::Queue>,
    templates: Arc<bilibi_templates::Templates>,
    settings: Arc<bilibi_settings::Settings>,
    ports: Arc<bilibi_ports::Ports>,
) -> bilibi_module_registry::Result<()> {
    SERVICES
        .set(Services {
            events,
            records,
            parties,
            currencies,
            products,
            custom_fields,
            queue,
            templates,
            settings,
            ports,
        })
        .map_err(|_| {
            bilibi_module_registry::RegistryError::Service("duplicate commerce binding".into())
        })
}
// Discovery, dependent plans and the transaction must agree on the write right.
pub(crate) const fn write_capability(action: &str) -> &'static str {
    match action.as_bytes() {
        b"return.create" | b"return.transition" => crate::RETURNS_MANAGE,
        _ => MANAGE,
    }
}

struct Write(&'static str);
impl Write {
    // Watchers binds the order itself; derive its company rather than letting
    // an automation choose a different workplace.
    async fn input(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        v: &Value,
    ) -> bilibi_agent_api::Result<Value> {
        if self.0 != "order.transition" || v.get("company_id").is_some() {
            return Ok(v.clone());
        }
        if s.principal() != Some("watchers") {
            return Err(bilibi_agent_api::invalid(
                "company_id",
                "Choose the order's workplace.",
            ));
        }
        let id = prepare::integer(v, "id")?;
        let row = c
            .query_opt(
                "SELECT company_id FROM commerce_sales_documents WHERE tenant_id=$1 AND id=$2 AND kind='order'",
                &[&s.tenant(), &id],
            )
            .await?
            .ok_or(Error::NotFound)?;
        let mut input = v.clone();
        input["company_id"] = json!(row.get::<_, i64>(0));
        Ok(input)
    }
    async fn prepare(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        v: &Value,
        tx: Option<&MutationTransaction<'_>>,
    ) -> bilibi_agent_api::Result<prepare::Prepared> {
        let company = prepare::integer(v, "company_id")?;
        crate::authorize(c, s, company, write_capability(self.0)).await?;
        if self.0 == "order.transition" && prepare::text(v, "status") == "confirmed" {
            crate::authorize(c, s, company, CONFIRM).await?;
        }
        if tx.is_none() {
            bilibi_company::preview_writable_company(c, company, "company_id")?;
        }
        let company_row = c
            .query_opt(
                "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR NO KEY UPDATE",
                &[&s.tenant(), &company],
            )
            .await?
            .ok_or(Error::NotFound)?;
        if company_row.get::<_, String>(0) == "archived" {
            return Err(bilibi_agent_api::invalid(
                "company_id",
                "This company is archived; nothing in it can change.",
            ));
        }
        self.prepare_authorized(c, s, v, tx).await
    }

    // Private to the write handlers. Counter undo authorizes one full reversal
    // itself, then uses the same validation, storage and events as a return.
    async fn prepare_authorized(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        v: &Value,
        tx: Option<&MutationTransaction<'_>>,
    ) -> bilibi_agent_api::Result<prepare::Prepared> {
        let services = services()?;
        prepare::prepare(
            c,
            s,
            v,
            self.0,
            &services.records,
            &services.parties,
            &services.currencies,
            &services.products,
            &services.custom_fields,
            &services.ports,
            tx,
        )
        .await
    }
}
impl WriteHandler for Write {
    fn creates(&self) -> Option<CreatedRecord> {
        let kind = match self.0 {
            "quotation.create" => records::QUOTATION_KIND,
            "order.create" => records::ORDER_KIND,
            "delivery.create" => records::DELIVERY_KIND,
            "return.create" => records::RETURN_KIND,
            _ => return None,
        };
        Some(CreatedRecord {
            kind,
            id_pointer: "/id",
        })
    }
    fn accepts_references(&self) -> &'static [(&'static str, &'static str)] {
        plan_refs::accepts_for(self.0)
    }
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
            let input = self.input(c, s, v).await?;
            Ok(self.prepare(c, s, &input, None).await?.review().into())
        })
    }
    fn preview_dependent<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        v: &'a Value,
        references: &'a PlanReferences,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let input = self.input(c, s, v).await?;
            Ok(
                plan_refs::preview_dependent_write(c, s, self.0, &input, references)
                    .await?
                    .into(),
            )
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move { Ok(commit_write(self.0, tx, s, v).await?.into()) })
    }
}

/// The one write path every operation uses: authorize the company, prepare the
/// facts, save the document and record its events. Callers that post several
/// documents (a counter sale) call it again on the same transaction.
pub(crate) async fn commit_write(
    action: &'static str,
    tx: &mut MutationTransaction<'_>,
    s: &Scope,
    v: &Value,
) -> bilibi_agent_api::Result<Value> {
    let w = Write(action);
    let input = w.input(tx.sql(), s, v).await?;
    let v = &input;
    let company = prepare::integer(v, "company_id")?;
    crate::authorize(tx.sql(), s, company, write_capability(action)).await?;
    bilibi_company::require_writable(tx.sql(), s, company, true)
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
    let p = w.prepare(tx.sql(), s, v, Some(tx)).await?;
    apply_prepared(tx, s, p).await
}

async fn apply_prepared(
    tx: &mut MutationTransaction<'_>,
    s: &Scope,
    p: prepare::Prepared,
) -> bilibi_agent_api::Result<Value> {
    if let Some(code) = &p.assigns_currency {
        let services = services()?;
        services
            .currencies
            .check(tx, s, code)
            .await?
            .map_err(|e| bilibi_agent_api::invalid("currency_code", e.message()))?;
    }
    let created = p.old.is_none();
    let changed = p.old.as_ref().is_some_and(|r| r.status != p.target);
    let record = store::apply(
        tx,
        s,
        p.company,
        &p.kind,
        p.old,
        p.facts,
        p.shipping,
        p.custom_fields,
        &p.target,
        &p.reason,
        p.quotation,
        p.external,
    )
    .await?;
    let loaded = crate::external::is_marked(&record);
    if record.kind == "order" && (created || changed) && !loaded {
        let services = services()?;
        let name = if created {
            ORDER_CREATED
        } else {
            ORDER_TRANSITIONED
        };
        services
            .events
            .record(
                tx,
                NewEvent {
                    name,
                    subject: &format!("order:{}", record.id),
                    key: &format!("order:{}:revision:{}", record.id, record.revision),
                    payload: json!({
                        "company_id": p.company,
                        "order_id": record.id,
                        "revision": record.revision,
                        "status": record.status
                    }),
                },
            )
            .await?;
    }
    if record.kind == "delivery" && record.status == "delivered" && changed {
        let services = services()?;
        let lines = record.facts["lines"]
            .as_array()
            .ok_or(bilibi_database::Error::Internal)?;
        for (index, line) in lines.iter().enumerate() {
            services
                .events
                .record(
                    tx,
                    NewEvent {
                        name: DELIVERED,
                        subject: &format!("delivery:{}", record.id),
                        key: &format!(
                            "delivery:{}:revision:{}:delivered:line:{}",
                            record.id,
                            record.revision,
                            index + 1
                        ),
                        payload: json!({
                            "company_id": p.company,
                            "delivery_id": record.id,
                            "delivery_number": record.code,
                            "revision": record.revision,
                            "status": record.status,
                            "order_id": record.facts["order_id"],
                            "order_number": record.facts["order_number"],
                            "order_revision": record.facts["order_revision"],
                            "customer_kind": record.facts["customer_kind"],
                            "customer_id": record.facts["customer_id"],
                            "customer_code": record.facts["customer_code"],
                            "reference": record.facts["reference"],
                            "part_index": index + 1,
                            "part_count": lines.len(),
                            "lines": [line]
                        }),
                    },
                )
                .await?;
        }
    }
    if record.kind == "return" && record.status == "received" && changed {
        let services = services()?;
        let lines = record.facts["lines"]
            .as_array()
            .ok_or(bilibi_database::Error::Internal)?;
        for (index, line) in lines.iter().enumerate() {
            services
                .events
                .record(
                    tx,
                    NewEvent {
                        name: RETURN_RECEIVED,
                        subject: &format!("return:{}", record.id),
                        key: &format!(
                            "return:{}:revision:{}:received:line:{}",
                            record.id,
                            record.revision,
                            index + 1
                        ),
                        payload: json!({
                            "company_id": p.company,
                            "return_id": record.id,
                            "return_number": record.code,
                            "revision": record.revision,
                            "status": record.status,
                            "order_id": record.facts["order_id"],
                            "order_number": record.facts["order_number"],
                            "order_revision": record.facts["order_revision"],
                            "customer_kind": record.facts["customer_kind"],
                            "customer_id": record.facts["customer_id"],
                            "customer_code": record.facts["customer_code"],
                            "currency_code": record.facts["currency_code"],
                            "incoterm_code": record.facts["incoterm_code"],
                            "payment_term_code": record.facts["payment_term_code"],
                            "reference": record.facts["reference"],
                            "reason": record.facts["reason"],
                            "subtotal": record.facts["subtotal"],
                            "tax_total": record.facts["tax_total"],
                            "total": record.facts["total"],
                            "part_index": index + 1,
                            "part_count": lines.len(),
                            "lines": [line]
                        }),
                    },
                )
                .await?;
        }
    }
    if record.kind == "order" && changed && !loaded {
        let services = services()?;
        let lines = record.facts["lines"]
            .as_array()
            .ok_or(bilibi_database::Error::Internal)?;
        let subject = format!("order:{}", record.id);
        for (index, line) in lines.iter().enumerate() {
            let key = format!(
                "order:{}:revision:{}:status:line:{}",
                record.id,
                record.revision,
                index + 1
            );
            let payload = json!({
                "company_id": p.company,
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
                        name: STATUS_CHANGED,
                        subject: &subject,
                        key: &key,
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
                            name: CONFIRMED,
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
    }
    Ok(json!({
        "id": record.id,
        "number": record.code,
        "record": record.snapshot(),
    }))
}
/// Preview one registered write without persisting it.
pub(crate) async fn preview_write(
    action: &'static str,
    c: &dyn OperationClient,
    s: &Scope,
    v: &Value,
) -> bilibi_agent_api::Result<Value> {
    let write = Write(action);
    let input = write.input(c, s, v).await?;
    Ok(write.prepare(c, s, &input, None).await?.review())
}
/// Preview one registered write on an open commit transaction.
pub(crate) async fn preview_on_tx(
    action: &'static str,
    tx: &MutationTransaction<'_>,
    s: &Scope,
    v: &Value,
) -> bilibi_agent_api::Result<Value> {
    let write = Write(action);
    let input = write.input(tx.sql(), s, v).await?;
    Ok(write.prepare(tx.sql(), s, &input, Some(tx)).await?.review())
}
pub(crate) fn schema(action: &str) -> Value {
    if action == "delivery.create" {
        let lot_item = json!({"type":"object","required":["lot_code","quantity"],"properties":{"lot_code":{"type":"string","maxLength":255},"quantity":{"type":"string","maxLength":30}}});
        return json!({"type":"object","required":["company_id"],"properties":{
            "company_id":{"type":"integer","minimum":1},
            "order_id":{"type":"integer","minimum":1},
            "order_number":{"type":"integer","minimum":1},
            "packing_list_id":{"type":"integer","minimum":1},
            "packing_number":{"type":"string","maxLength":64},
            "packing_chunk":{"type":"integer","minimum":1},
            "reference":{"type":"string","maxLength":200},
            "ship_to":{"type":"string","maxLength":1600},
            "lines":{"type":"array","items":{"type":"object","required":["order_line_number","quantity"],"properties":{"order_line_number":{"type":"integer","minimum":1},"quantity":{"type":"string","maxLength":30},"lot_code":{"type":"string","maxLength":255,"nullable":true,"description":"Optional lot code for the full line quantity (omit to issue oldest lot first)."},"lots":{"type":"array","nullable":true,"description":"Optional multi-lot or partial-lot allocations (pass either lot_code or lots, not both).","items":lot_item}}}}
        }});
    }
    if action == "delivery.update" {
        let lot_item = json!({"type":"object","required":["lot_code","quantity"],"properties":{"lot_code":{"type":"string","maxLength":255},"quantity":{"type":"string","maxLength":30}}});
        return json!({"type":"object","required":["company_id","id","revision","lines"],"properties":{
            "company_id":{"type":"integer","minimum":1},
            "id":{"type":"integer","minimum":1,"description":"Internal delivery ID. Supports same-plan {\"$ref\":\"N.id\"}."},
            "revision":{"type":"integer","minimum":1},
            "lines":{"type":"array","items":{"type":"object","properties":{"line_number":{"type":"integer","minimum":1,"description":"1-based delivery line number (or pass order_line_number)."},"order_line_number":{"type":"integer","minimum":1,"description":"1-based source sales order line number when line_number is omitted."},"lot_code":{"type":"string","maxLength":255,"nullable":true,"description":"Single lot code for the full line quantity, or null/empty to revert to oldest lot first."},"lots":{"type":"array","nullable":true,"description":"Explicit lot allocations for the line, or [] to revert to oldest lot first.","items":lot_item}}}}
        }});
    }
    if action == "delivery.transition" {
        return json!({"type":"object","required":["company_id","revision","status"],"properties":{
            "company_id":{"type":"integer","minimum":1},
            "id":{"type":"integer","minimum":1,"description":"Internal delivery ID (or pass number instead). Supports same-plan {\"$ref\":\"N.id\"}."},
            "number":{"type":"string","maxLength":32,"description":"User-facing delivery number (e.g. \"2\" or \"#2\") when id is omitted."},
            "revision":{"type":"integer","minimum":1},
            "status":{"type":"string","enum":["shipped","delivered","cancelled"]},
            "reason":{"type":"string","maxLength":500}
        }});
    }
    if action == "return.create" {
        return json!({"type":"object","required":["company_id"],"properties":{
            "company_id":{"type":"integer","minimum":1},
            "order_id":{"type":"integer","minimum":1},
            "order_number":{"type":"integer","minimum":1},
            "reference":{"type":"string","maxLength":200},
            "reason":{"type":"string","maxLength":500},
            "lines":{"type":"array","items":{"type":"object","required":["order_line_number","quantity"],"properties":{"order_line_number":{"type":"integer","minimum":1},"quantity":{"type":"string","maxLength":30}}}}
        }});
    }
    if action == "return.transition" {
        return json!({"type":"object","required":["company_id","revision","status"],"properties":{
            "company_id":{"type":"integer","minimum":1},
            "id":{"type":"integer","minimum":1,"description":"Internal sales return ID (or pass number instead). Supports same-plan {\"$ref\":\"N.id\"}."},
            "number":{"type":"string","maxLength":32,"description":"User-facing return number (e.g. \"2\" or \"#2\") when id is omitted."},
            "revision":{"type":"integer","minimum":1},
            "status":{"type":"string","enum":["received","cancelled"]},
            "reason":{"type":"string","maxLength":500}
        }});
    }
    if action == "order.update_shipping" {
        return json!({"type":"object","required":["company_id","id","revision"],"properties":{
            "company_id":{"type":"integer","minimum":1},
            "id":{"type":"integer","minimum":1},
            "revision":{"type":"integer","minimum":1},
            "container_type":{"type":"string","maxLength":80,"nullable":true},
            "container_count":{"type":"integer","minimum":1,"maximum":10000,"nullable":true},
            "vessel_voyage":{"type":"string","maxLength":200,"nullable":true},
            "seal_number":{"type":"string","maxLength":120,"nullable":true},
            "port_of_loading":{"type":"string","maxLength":160,"nullable":true},
            "port_of_discharge":{"type":"string","maxLength":160,"nullable":true},
            "etd":{"type":"string","maxLength":10,"nullable":true},
            "eta":{"type":"string","maxLength":10,"nullable":true}
        }});
    }
    let line = json!({"type":"object","properties":{
        "product_id":{"type":"integer","minimum":1,"nullable":true},
        "description":{"type":"string","maxLength":500},
        "quantity":{"type":"string","maxLength":30},
        "unit":{"type":"string","maxLength":80},
        "unit_price":{"type":"string","maxLength":30,"description":"Up to 4 decimals, kept as entered; line amounts round to the currency's places."},
        "tax_code":{"type":"string","maxLength":50,"nullable":true,"description":"Company tax code (see commerce.sales.tax_codes.list when a tax catalog is mounted). Omit, pass null, or pass NONE for 0% tax."},
        "tax_rate":{"type":"string","maxLength":30,"nullable":true,"description":"Tax percentage (0 to 100). Optional when a tax catalog is mounted: omit to auto-fill from tax_code (or 0 for NONE/blank)."}
    }});
    let mut schema = json!({"type":"object","required":["company_id"],"properties":{
        "company_id":{"type":"integer","minimum":1},
        "id":{"type":"integer","minimum":1},
        "number":{"type":"string","maxLength":32,"description":"User-facing document number (e.g. \"2\" or \"#2\") when id is omitted."},
        "revision":{"type":"integer","minimum":1},
        "price_on":{"type":"string","maxLength":10},
        "customer_kind":{"type":"string","enum":["company","person"]},
        "customer_code":{"type":"string","maxLength":255},
        "contact_id":{"type":"integer","minimum":1,"nullable":true},
        "currency_code":{"type":"string","maxLength":3},
        "prices_include_tax":{"type":"boolean","description":"Whether unit prices on this document include tax (default false)."},
        "valid_until":{"type":"string","maxLength":10},
        "reference":{"type":"string","maxLength":200,"nullable":true},
        "incoterm_code":{"type":"string","maxLength":32,"nullable":true},
        "payment_term_code":{"type":"string","maxLength":50,"nullable":true},
        "quotation_id":{"type":"integer","minimum":1},
        "quotation_number":{"type":"integer","minimum":1},
        "status":{"type":"string","enum":["sent","accepted","rejected","expired","confirmed","cancelled"]},
        "reason":{"type":"string","maxLength":500},
        "lines":{"type":"array","items":line},
        "shipping":shipping::schema(),
        "custom":custom::schema()
    }});
    let (allowed, required): (&[&str], &[&str]) = match action {
        "quotation.create" => (
            &[
                "company_id",
                "customer_kind",
                "customer_code",
                "contact_id",
                "currency_code",
                "prices_include_tax",
                "price_on",
                "valid_until",
                "reference",
                "incoterm_code",
                "payment_term_code",
                "lines",
                "custom",
            ],
            &[
                "company_id",
                "customer_kind",
                "customer_code",
                "currency_code",
                "valid_until",
            ],
        ),
        "quotation.update" => (
            &[
                "company_id",
                "id",
                "revision",
                "customer_kind",
                "customer_code",
                "contact_id",
                "currency_code",
                "prices_include_tax",
                "price_on",
                "valid_until",
                "reference",
                "incoterm_code",
                "payment_term_code",
                "lines",
                "custom",
            ],
            &["company_id", "id", "revision"],
        ),
        "order.create" => (
            &[
                "company_id",
                "customer_kind",
                "customer_code",
                "currency_code",
                "prices_include_tax",
                "price_on",
                "reference",
                "incoterm_code",
                "payment_term_code",
                "lines",
                "quotation_id",
                "quotation_number",
                "shipping",
                "custom",
            ],
            &["company_id"],
        ),
        "order.update" => (
            &[
                "company_id",
                "id",
                "revision",
                "customer_kind",
                "customer_code",
                "currency_code",
                "prices_include_tax",
                "price_on",
                "reference",
                "incoterm_code",
                "payment_term_code",
                "lines",
                "shipping",
                "custom",
            ],
            &["company_id", "id", "revision"],
        ),
        _ => (
            &["company_id", "id", "number", "revision", "status", "reason"],
            &["company_id", "revision", "status"],
        ),
    };
    if let Some(properties) = schema["properties"].as_object_mut() {
        properties.retain(|key, _| allowed.contains(&key.as_str()));
    }
    schema["required"] = json!(required);
    if action == "order.transition" {
        schema["required"] = json!(["revision", "status"]);
    }
    if action.ends_with("transition") {
        if action.starts_with("quotation") {
            schema["properties"]["status"]["enum"] =
                json!(["sent", "accepted", "rejected", "expired"]);
            schema["properties"]["status"]["description"] = json!(
                "Target status. Setting 'sent' only updates the quotation status manually and does NOT email the customer; use commerce.sales.quotation.send_email to email the quotation PDF."
            );
        } else {
            schema["properties"]["status"]["enum"] = json!(["confirmed", "cancelled"]);
        }
    }
    if action == "quotation.update" {
        schema["properties"]["lines"]["description"] = json!(
            "Supplying lines replaces the entire line list — omitting an existing line removes it. To add, edit, or remove individual lines without resending all lines, use commerce.sales.quotation.patch_lines."
        );
    } else if action == "order.update" {
        schema["properties"]["lines"]["description"] = json!(
            "Supplying lines replaces the entire line list — omitting an existing line removes it. To add, edit, or remove individual lines without resending all lines, use commerce.sales.order.patch_lines."
        );
    }
    schema
}
pub(crate) fn output_schema(action: &str) -> Value {
    let mut record_properties = json!({
        "id": {"type": "integer", "description": "Internal record ID."},
        "number": {"type": "string", "description": "User-facing document number for this document kind and company."},
        "code": {"type": "string", "description": "User-facing document number as text (same value as number)."},
        "revision": {"type": "integer"},
        "external_source": {"type": "string"},
        "external_reference": {"type": "string"},
        "external_on": {"type": "string"},
        "kind": {"type": "string", "enum": ["quotation", "order", "delivery", "return"]},
        "status": {"type": "string"},
        "facts": {"type": "object"}
    });
    if action.starts_with("order.") {
        record_properties["shipping"] = json!({"type": "object"});
    }
    if action.starts_with("quotation.") || action.starts_with("order.") {
        record_properties["custom_fields"] = json!({"type": "object"});
    }
    json!({
        "type": "object",
        "required": ["id", "number", "record"],
        "properties": {
            "id": {"type": "integer", "description": "Internal record ID (use for update, transition, get, and $ref links)."},
            "number": {"type": "string", "description": "User-facing document number for this document kind and company (assigned on commit; distinct from internal id)."},
            "record": {
                "type": "object",
                "required": ["id", "number", "code", "revision", "kind", "status", "facts"],
                "properties": record_properties
            }
        }
    })
}
macro_rules! op {
    ($key:literal,$title:literal,$action:literal $(, say: [$($say:literal),+])?) => {
        op!($key, $title, $title, $action $(, say: [$($say),+])?)
    };
    ($key:literal,$title:literal,$summary:literal,$action:literal $(, say: [$($say:literal),+])?) => {
        Operation {
            key: $key,
            title: $title,
            summary: $summary,
            keywords: &[
                "sales",
                "commerce",
                "quotation",
                "order",
                "return",
                "catalog",
                $($($say),+)?
            ],
            capability: write_capability($action),
            input: || schema($action),
            output: || output_schema($action),
            handler: Handler::SafeWrite(&Write($action)),
            channels: Channels::Every,
            step_up: &[],
        }
    };
}
inventory::submit! {Contribution::new(DEFINITIONS,"commerce/sales.operations",Provenance{module:MODULE,source:file!(),line:line!()},&Definitions{
operations:&[
op!("commerce.sales.delivery.create","Create a delivery order","delivery.create"),
op!(
    "commerce.sales.delivery.update",
    "Update delivery lots",
    "Set, change or clear lot allocations on a draft delivery order without changing line quantities (omitting or clearing lots issues oldest lot first).",
    "delivery.update"
),
op!("commerce.sales.delivery.transition","Ship, deliver or cancel a delivery order","delivery.transition"),
op!("commerce.sales.return.create","Create a sales return order","return.create"),
op!("commerce.sales.return.transition","Receive or cancel a sales return order","return.transition"),
op!("commerce.sales.quotation.create","Create a quotation","quotation.create", say: ["quote a customer", "give a price", "prepare a proposal"]),
crate::duplicate::OPERATION,
op!(
    "commerce.sales.quotation.update",
    "Edit a draft quotation",
    "Edit header fields or replace all lines on a draft quotation. Supplying lines replaces the entire line list — omitting an existing line removes it. To add, edit, or remove individual lines without resending all lines, use commerce.sales.quotation.patch_lines.",
    "quotation.update"
),
crate::line_patch::QUOTATION_OPERATION,
crate::quotation_email::OPERATION,
op!(
    "commerce.sales.quotation.transition",
    "Change quotation status (manual)",
    "Update a quotation's status manually (for example mark as sent, accepted, rejected or expired). Setting status to 'sent' only flips the status and does NOT email the customer; use commerce.sales.quotation.send_email to email the quotation PDF.",
    "quotation.transition"
),
op!("commerce.sales.order.create","Create a sales order","order.create", say: ["customer placed an order", "sell something"]),
crate::duplicate::COPY_ORDER_TO_QUOTATION,
op!(
    "commerce.sales.order.update",
    "Edit a draft sales order",
    "Edit header fields or replace all lines on a draft sales order. Supplying lines replaces the entire line list — omitting an existing line removes it. To add, edit, or remove individual lines without resending all lines, use commerce.sales.order.patch_lines.",
    "order.update"
),
crate::line_patch::ORDER_OPERATION,
op!("commerce.sales.order.update_shipping","Update order shipping metadata","order.update_shipping"),
op!("commerce.sales.order.transition","Confirm or cancel a sales order","order.transition"),
    crate::counter_sale::OPERATION],guides:&[]})}
