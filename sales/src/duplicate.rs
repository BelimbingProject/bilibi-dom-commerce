//! Duplicate an existing quotation or copy a sales order (in any status) into
//! a new draft quotation, preserving lines and header defaults with optional
//! customer, contact, company, pricing date, validity date, reference, trade
//! term and custom-field overrides.
use crate::{
    catalog, custom, operations::services, plan_refs, prepare, records, store, Record, MANAGE,
    MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, CreatedRecord, Error, Handler, Operation, OperationClient, OperationFuture,
    PlanReferences, Result, WriteHandler,
};
use bilibi_database::MutationTransaction;
use bilibi_party_ids::{OrganisationId, PartyId, PersonId};
use bilibi_records::Records;
use bilibi_tenancy::{PartyProofs, Scope};
use serde_json::{json, Value};
use std::str::FromStr;

const DEFAULT_VALIDITY_DAYS: i64 = 30;

pub(crate) fn parse_companies(v: &Value) -> Result<(i64, i64, bool)> {
    let source = prepare::integer(v, "company_id")?;
    let (dest, has_target) = match v.get("target_company_id") {
        None | Some(Value::Null) => (source, false),
        Some(_) => (prepare::integer(v, "target_company_id")?, true),
    };
    Ok((source, dest, has_target))
}

pub(crate) async fn authorize_source(
    c: &dyn OperationClient,
    s: &Scope,
    source_company: i64,
) -> Result<()> {
    match crate::authorize(c, s, source_company, VIEW).await {
        Ok(()) => Ok(()),
        Err(Error::Forbidden) => crate::authorize(c, s, source_company, MANAGE).await,
        Err(err) => Err(err),
    }
}

pub(crate) async fn authorize_target(
    c: &dyn OperationClient,
    s: &Scope,
    dest_company: i64,
    has_target: bool,
) -> Result<()> {
    match crate::authorize(c, s, dest_company, MANAGE).await {
        Ok(()) => Ok(()),
        Err(Error::InvalidInput(mut fields)) if has_target => {
            if let Some(messages) = fields.remove("company_id") {
                fields.insert("target_company_id".into(), messages);
            }
            Err(Error::InvalidInput(fields))
        }
        Err(err) => Err(err),
    }
}

async fn verify_customer_by_id(
    c: &dyn OperationClient,
    scope: &Scope,
    dest_company: i64,
    records: &Records,
    parties: &PartyProofs,
    customer_kind: &str,
    customer_id: i64,
) -> Result<catalog::VerifiedCustomer> {
    let party = match customer_kind {
        "company" => OrganisationId::new(customer_id)
            .ok()
            .map(PartyId::Organisation),
        "person" => PersonId::new(customer_id).ok().map(PartyId::Person),
        _ => {
            return Err(bilibi_agent_api::invalid(
                "customer_kind",
                "Choose Company or Person.",
            ));
        }
    };
    let unavailable = || {
        bilibi_agent_api::invalid(
            "customer_id",
            "That Core company or person is not available.",
        )
    };
    let Some(party) = party else {
        return Err(unavailable());
    };
    if records
        .check(c, scope, customer_kind, &customer_id.to_string())
        .await?
        .is_err()
    {
        return Err(unavailable());
    }
    let identity = match parties.party_identity(c, scope, party).await {
        Ok(identity) => identity,
        Err(bilibi_database::Error::NotFound) => return Err(unavailable()),
        Err(error) => return Err(error.into()),
    };
    if identity.status != "active"
        || (customer_kind == "company" && identity.record_id() == dest_company)
    {
        return Err(bilibi_agent_api::invalid(
            "customer_id",
            "Choose an active customer other than the current company.",
        ));
    }
    Ok(catalog::VerifiedCustomer {
        kind: customer_kind.to_owned(),
        id: identity.record_id(),
        code: identity.code,
        name: identity.name,
    })
}

async fn resolve_customer(
    c: &dyn OperationClient,
    scope: &Scope,
    dest_company: i64,
    source: &Record,
    v: &Value,
    records: &Records,
    parties: &PartyProofs,
) -> Result<catalog::VerifiedCustomer> {
    let has_kind = v.get("customer_kind").is_some_and(|x| !x.is_null());
    let has_id = v.get("customer_id").is_some_and(|x| !x.is_null());
    let has_code = v.get("customer_code").is_some_and(|x| !x.is_null());
    if has_id && has_code {
        return Err(bilibi_agent_api::invalid(
            "customer_id",
            "Choose a customer by customer_id or customer_code, not both.",
        ));
    }
    let source_kind = prepare::text(&source.facts, "customer_kind");
    let customer_kind = if has_kind {
        prepare::required(v, "customer_kind", 20)?
    } else {
        source_kind.to_owned()
    };
    if !matches!(customer_kind.as_str(), "company" | "person") {
        return Err(bilibi_agent_api::invalid(
            "customer_kind",
            "Choose Company or Person.",
        ));
    }
    if has_kind && !has_id && !has_code && customer_kind != source_kind {
        return Err(bilibi_agent_api::invalid(
            "customer_id",
            "Provide customer_id or customer_code when changing customer_kind.",
        ));
    }
    if has_id {
        let id = prepare::integer(v, "customer_id")?;
        verify_customer_by_id(c, scope, dest_company, records, parties, &customer_kind, id).await
    } else if has_code {
        let code = prepare::required(v, "customer_code", 255)?;
        catalog::verify_customer(
            c,
            scope,
            dest_company,
            records,
            parties,
            &customer_kind,
            &code,
        )
        .await
    } else if let Some(id) = source.facts["customer_id"].as_i64().filter(|id| *id > 0) {
        verify_customer_by_id(c, scope, dest_company, records, parties, &customer_kind, id).await
    } else {
        let code = prepare::text(&source.facts, "customer_code");
        catalog::verify_customer(
            c,
            scope,
            dest_company,
            records,
            parties,
            &customer_kind,
            code,
        )
        .await
    }
}

fn default_valid_until(today_str: &str) -> Result<String> {
    let base =
        jiff::civil::Date::from_str(today_str).map_err(|_| bilibi_database::Error::Internal)?;
    let target = base
        .checked_add(jiff::Span::new().days(DEFAULT_VALIDITY_DAYS))
        .map_err(|_| bilibi_database::Error::Internal)?;
    Ok(target.to_string())
}

async fn prepare_source_lines(
    c: &dyn OperationClient,
    scope: &Scope,
    records: &Records,
    source_lines: &[Value],
) -> Result<Vec<Value>> {
    if source_lines.len() > 100 {
        return Err(bilibi_agent_api::invalid("lines", "Use up to 100 lines."));
    }
    let mut out = Vec::with_capacity(source_lines.len());
    for line in source_lines {
        let mut copy = json!({
            "description": prepare::text(line, "description"),
            "quantity": prepare::text(line, "quantity"),
            "unit": prepare::text(line, "unit"),
            "unit_price": prepare::text(line, "unit_price"),
            "tax_code": line.get("tax_code").cloned().unwrap_or(Value::Null),
            "tax_rate": prepare::text(line, "tax_rate"),
        });
        if let Some(pid) = line["product_id"].as_i64().filter(|id| *id > 0) {
            if let Ok(reference) = records.check(c, scope, "product", &pid.to_string()).await? {
                if let Ok(resolved_id) = reference.id.parse::<i64>() {
                    copy["product_id"] = json!(resolved_id);
                }
            }
        }
        if let Some(incl) = line.get("price_includes_tax").and_then(Value::as_bool) {
            copy["price_includes_tax"] = json!(incl);
        }
        out.push(copy);
    }
    Ok(out)
}

async fn apply_duplicate_terms(
    c: &dyn OperationClient,
    tenant: i64,
    dest_company: i64,
    source: &Record,
    v: &Value,
    facts: &mut Value,
) -> Result<()> {
    if v.get("incoterm_code").is_some() {
        let patch = json!({ "incoterm_code": v["incoterm_code"] });
        prepare::apply_terms(c, tenant, dest_company, &patch, facts, None, None).await?;
    } else if let Some(code) = source.facts["incoterm_code"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(term) = catalog::get_incoterm(c, tenant, dest_company, code).await? {
            if term.active {
                facts["incoterm_code"] = json!(term.code);
                facts["incoterm_description"] = json!(term.description);
            }
        }
    }

    if v.get("payment_term_code").is_some() {
        let patch = json!({ "payment_term_code": v["payment_term_code"] });
        prepare::apply_terms(c, tenant, dest_company, &patch, facts, None, None).await?;
    } else if let Some(code) = source.facts["payment_term_code"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if let Some(term) = catalog::get_payment_term_by_code(c, tenant, dest_company, code).await?
        {
            if term.active {
                facts["payment_term_code"] = json!(term.code);
                facts["payment_term_description"] = json!(term.description);
                facts["payment_term_rule_kind"] = json!(term.rule_kind);
                facts["payment_term_net_days"] = json!(term.net_days);
            }
        }
    }
    Ok(())
}

async fn apply_duplicate_contact(
    c: &dyn OperationClient,
    scope: &Scope,
    source: &Record,
    v: &Value,
    customer_kind: &str,
    customer_id: i64,
    customer_changed: bool,
    facts: &mut Value,
    records: &Records,
    parties: &PartyProofs,
) -> Result<()> {
    match v.get("contact_id") {
        Some(Value::Null) => {}
        Some(_) => {
            let id = prepare::integer(v, "contact_id")?;
            let (contact_id, contact_code, contact_name) =
                catalog::verify_contact(c, scope, records, parties, customer_kind, customer_id, id)
                    .await?;
            facts["contact_id"] = json!(contact_id);
            facts["contact_code"] = json!(contact_code);
            facts["contact_name"] = json!(contact_name);
        }
        None if !customer_changed => {
            if let Some(src_contact_id) = source.facts["contact_id"].as_i64().filter(|id| *id > 0) {
                match catalog::verify_contact(
                    c,
                    scope,
                    records,
                    parties,
                    customer_kind,
                    customer_id,
                    src_contact_id,
                )
                .await
                {
                    Ok((contact_id, contact_code, contact_name)) => {
                        facts["contact_id"] = json!(contact_id);
                        facts["contact_code"] = json!(contact_code);
                        facts["contact_name"] = json!(contact_name);
                    }
                    Err(Error::InvalidInput(_)) => {}
                    Err(err) => return Err(err),
                }
            }
        }
        None => {}
    }
    Ok(())
}

async fn prepare_copy(
    c: &dyn OperationClient,
    scope: &Scope,
    source_kind: &str,
    v: &Value,
    tx: Option<&MutationTransaction<'_>>,
) -> Result<prepare::Prepared> {
    let (source_company, dest_company, _) = parse_companies(v)?;
    let source_id = prepare::integer(v, "id")?;
    let source = store::get(c, scope.tenant(), source_company, source_kind, source_id)
        .await?
        .ok_or(Error::NotFound)?;

    let sql = match tx {
        Some(tx) => tx.sql(),
        None => c.transaction().ok_or(bilibi_database::Error::Internal)?,
    };
    let svc = services()?;

    let customer = resolve_customer(
        c,
        scope,
        dest_company,
        &source,
        v,
        &svc.records,
        &svc.parties,
    )
    .await?;
    let (customer_kind, customer_id, customer_code, customer_name) =
        (customer.kind, customer.id, customer.code, customer.name);
    let customer_changed = customer_kind != prepare::text(&source.facts, "customer_kind")
        || Some(customer_id) != source.facts["customer_id"].as_i64();

    let curr = prepare::currency(
        sql,
        scope,
        prepare::text(&source.facts, "currency_code"),
        &svc.currencies,
    )
    .await?;
    let places = curr.minor_units;

    let today_str = prepare::today(c, scope, dest_company).await?;
    let price_on = match v.get("price_on") {
        None | Some(Value::Null) => today_str.clone(),
        Some(_) if prepare::text(v, "price_on").is_empty() => today_str.clone(),
        Some(_) => prepare::date(v, "price_on")?,
    };
    let _ = price_on
        .parse::<bilibi_product::Date>()
        .map_err(|_| bilibi_agent_api::invalid("price_on", "Choose a pricing date."))?;

    let valid_until = match v.get("valid_until") {
        Some(raw) if !raw.is_null() => {
            let d = prepare::date(v, "valid_until")?;
            if d < today_str {
                return Err(bilibi_agent_api::invalid(
                    "valid_until",
                    "Choose today or a later date.",
                ));
            }
            d
        }
        _ => {
            let src_valid = prepare::text(&source.facts, "valid_until");
            if src_valid.len() == 10
                && jiff::civil::Date::from_str(src_valid).is_ok()
                && src_valid >= today_str.as_str()
            {
                src_valid.to_owned()
            } else {
                default_valid_until(&today_str)?
            }
        }
    };

    let reference = match v.get("reference") {
        None => prepare::text(&source.facts, "reference").to_owned(),
        Some(Value::Null) => String::new(),
        Some(_) => prepare::optional_text(v, "reference", 200)?.unwrap_or_default(),
    };

    let source_lines = source.facts["lines"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let default_inclusive = source
        .facts
        .get("prices_include_tax")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let input_lines = prepare_source_lines(c, scope, &svc.records, source_lines).await?;
    let (lines, subtotal, tax_total) = prepare::resolve_lines(
        c,
        sql,
        scope,
        dest_company,
        &customer_kind,
        customer_id,
        &curr,
        default_inclusive,
        &price_on,
        &input_lines,
        &svc.records,
        &svc.products,
        crate::tax::TaxContext {
            ports: &svc.ports,
            existing: crate::tax::ExistingLines::Bag(source_lines),
        },
    )
    .await?;

    let mut facts = json!({
        "customer_kind": customer_kind,
        "customer_id": customer_id,
        "customer_code": customer_code,
        "customer_name": customer_name,
        "contact_id": Value::Null,
        "contact_code": Value::Null,
        "contact_name": Value::Null,
        "currency_code": curr.code,
        "prices_include_tax": default_inclusive,
        "price_on": price_on,
        "valid_until": valid_until,
        "reference": reference,
        "incoterm_code": Value::Null,
        "incoterm_description": Value::Null,
        "payment_term_code": Value::Null,
        "payment_term_description": Value::Null,
        "payment_term_rule_kind": Value::Null,
        "payment_term_net_days": Value::Null,
        "lines": lines,
        "subtotal": prepare::money(subtotal, places).to_string(),
        "tax_total": prepare::money(tax_total, places).to_string(),
        "total": prepare::money(subtotal + tax_total, places).to_string(),
    });
    apply_duplicate_contact(
        c,
        scope,
        &source,
        v,
        &customer_kind,
        customer_id,
        customer_changed,
        &mut facts,
        &svc.records,
        &svc.parties,
    )
    .await?;
    apply_duplicate_terms(c, scope.tenant(), dest_company, &source, v, &mut facts).await?;

    let carried = custom::carry_active(
        &svc.custom_fields,
        sql,
        scope,
        custom::QUOTATION_TYPE,
        &source.custom_fields,
    )
    .await?;
    let base_map = carried.as_object().cloned().unwrap_or_default();
    let patch = v
        .get("custom")
        .map(custom::parse_pairs)
        .transpose()?
        .unwrap_or_default();
    let custom_fields = custom::validate_and_merge(
        &svc.custom_fields,
        sql,
        tx,
        scope,
        "quotation",
        &patch,
        &base_map,
    )
    .await?;

    let reason = if source_kind == "order" {
        format!("Copied from sales order #{}", source.code)
    } else {
        format!("Duplicated from quotation #{}", source.code)
    };
    Ok(prepare::Prepared {
        company: dest_company,
        kind: "quotation".into(),
        code: String::new(),
        old: None,
        facts,
        shipping: json!({}),
        custom_fields,
        target: "draft".into(),
        reason,
        quotation: None,
        assigns_currency: Some(curr.code),
        external: None,
    })
}

pub(crate) async fn commit_copy(
    tx: &mut MutationTransaction<'_>,
    s: &Scope,
    source_kind: &str,
    v: &Value,
) -> Result<Record> {
    let (source_company, dest_company, has_target) = parse_companies(v)?;
    let dest_field = if has_target {
        "target_company_id"
    } else {
        "company_id"
    };
    authorize_source(tx.sql(), s, source_company).await?;
    authorize_target(tx.sql(), s, dest_company, has_target).await?;
    bilibi_company::require_writable(tx.sql(), s, dest_company, true)
        .await
        .map_err(|e| match e {
            bilibi_company::WriteError::Archived => bilibi_agent_api::invalid(
                dest_field,
                "This company is archived; nothing in it can change.",
            ),
            bilibi_company::WriteError::NotFound => Error::NotFound,
            bilibi_company::WriteError::Access(error) => error.into(),
            _ => bilibi_database::Error::Internal.into(),
        })?;
    let p = prepare_copy(tx.sql(), s, source_kind, v, Some(tx)).await?;
    if let Some(code) = &p.assigns_currency {
        let svc = services()?;
        svc.currencies
            .check(tx, s, code)
            .await?
            .map_err(|e| bilibi_agent_api::invalid("currency_code", e.message()))?;
    }
    store::apply(
        tx,
        s,
        p.company,
        &p.kind,
        None,
        p.facts,
        p.shipping,
        p.custom_fields,
        &p.target,
        &p.reason,
        None,
        None,
    )
    .await
    .map_err(Into::into)
}

async fn preview_copy(
    c: &dyn OperationClient,
    s: &Scope,
    source_kind: &str,
    v: &Value,
) -> Result<Value> {
    let (source_company, dest_company, has_target) = parse_companies(v)?;
    let dest_field = if has_target {
        "target_company_id"
    } else {
        "company_id"
    };
    authorize_source(c, s, source_company).await?;
    authorize_target(c, s, dest_company, has_target).await?;
    bilibi_company::preview_writable_company(c, dest_company, dest_field)?;
    let company_row = c
        .query_opt(
            "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR NO KEY UPDATE",
            &[&s.tenant(), &dest_company],
        )
        .await?
        .ok_or(Error::NotFound)?;
    if company_row.get::<_, String>(0) == "archived" {
        return Err(bilibi_agent_api::invalid(
            dest_field,
            "This company is archived; nothing in it can change.",
        ));
    }
    Ok(prepare_copy(c, s, source_kind, v, None).await?.review())
}

async fn commit_output(
    tx: &mut MutationTransaction<'_>,
    s: &Scope,
    source_kind: &str,
    v: &Value,
) -> Result<Value> {
    let record = commit_copy(tx, s, source_kind, v).await?;
    Ok(json!({
        "id": record.id,
        "number": record.code,
        "record": record.snapshot(),
    }))
}

struct DuplicateWrite;

impl WriteHandler for DuplicateWrite {
    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: records::QUOTATION_KIND,
            id_pointer: "/id",
        })
    }

    fn accepts_references(&self) -> &'static [(&'static str, &'static str)] {
        &[("id", records::QUOTATION_KIND)]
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
        Box::pin(async move { Ok(preview_copy(c, s, "quotation", v).await?.into()) })
    }

    fn preview_dependent<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        v: &'a Value,
        references: &'a PlanReferences,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            Ok(
                plan_refs::preview_dependent_duplicate(
                    c,
                    s,
                    records::QUOTATION_KIND,
                    v,
                    references,
                )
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
        Box::pin(async move { Ok(commit_output(tx, s, "quotation", v).await?.into()) })
    }
}

struct CopyOrderToQuotationWrite;

impl WriteHandler for CopyOrderToQuotationWrite {
    fn creates(&self) -> Option<CreatedRecord> {
        Some(CreatedRecord {
            kind: records::QUOTATION_KIND,
            id_pointer: "/id",
        })
    }

    fn accepts_references(&self) -> &'static [(&'static str, &'static str)] {
        &[("id", records::ORDER_KIND)]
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
        Box::pin(async move { Ok(preview_copy(c, s, "order", v).await?.into()) })
    }

    fn preview_dependent<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        v: &'a Value,
        references: &'a PlanReferences,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            Ok(
                plan_refs::preview_dependent_duplicate(c, s, records::ORDER_KIND, v, references)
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
        Box::pin(async move { Ok(commit_output(tx, s, "order", v).await?.into()) })
    }
}

fn schema() -> Value {
    json!({
        "type": "object",
        "required": ["company_id", "id"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "id": {"type": "integer", "minimum": 1},
            "target_company_id": {"type": "integer", "minimum": 1, "nullable": true},
            "customer_kind": {"type": "string", "enum": ["company", "person"]},
            "customer_id": {"type": "integer", "minimum": 1, "nullable": true},
            "customer_code": {"type": "string", "maxLength": 255, "nullable": true},
            "contact_id": {"type": "integer", "minimum": 1, "nullable": true},
            "price_on": {"type": "string", "maxLength": 10, "nullable": true},
            "valid_until": {"type": "string", "maxLength": 10, "nullable": true},
            "reference": {"type": "string", "maxLength": 200, "nullable": true},
            "incoterm_code": {"type": "string", "maxLength": 32, "nullable": true},
            "payment_term_code": {"type": "string", "maxLength": 50, "nullable": true},
            "custom": custom::schema()
        }
    })
}

pub(crate) const OPERATION: Operation = Operation {
    key: "commerce.sales.quotation.duplicate",
    title: "Duplicate a quotation",
    summary: "Copy an existing quotation (in any status) into a new draft quotation, with optional overrides for customer, contact, target company, pricing date, validity date, reference, trade terms or custom fields.",
    keywords: &["sales", "commerce", "quotation", "quote", "duplicate", "copy"],
    capability: MANAGE,
    input: schema,
    output: || crate::operations::output_schema("quotation.duplicate"),
    handler: Handler::SafeWrite(&DuplicateWrite),
    channels: Channels::Every,
    step_up: &[],
};

pub(crate) const COPY_ORDER_TO_QUOTATION: Operation = Operation {
    key: "commerce.sales.order.copy_to_quotation",
    title: "Copy a sales order to a quotation",
    summary: "Copy a sales order in any status into a new draft quotation, with optional customer, contact, date, reference, terms or custom overrides.",
    keywords: &[
        "sales",
        "commerce",
        "order",
        "quotation",
        "quote",
        "copy",
        "duplicate",
    ],
    capability: MANAGE,
    input: schema,
    output: || crate::operations::output_schema("quotation.duplicate"),
    handler: Handler::SafeWrite(&CopyOrderToQuotationWrite),
    channels: Channels::Every,
    step_up: &[],
};
