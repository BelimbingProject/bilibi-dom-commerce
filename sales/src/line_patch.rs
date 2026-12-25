//! Single-line add, update and remove operations on draft quotations and sales
//! orders without resending untouched lines.
use crate::{
    catalog, operations::services, plan_refs, prepare, records, store, Record, MANAGE, MODULE,
};
use bilibi_agent_api::{
    Channels, Error, Handler, Operation, OperationClient, OperationFuture, PlanReferences, Result,
    WriteHandler,
};
use bilibi_database::MutationTransaction;
use bilibi_tenancy::Scope;
use rust_decimal::Decimal;
use serde_json::{json, Value};
use std::{collections::BTreeMap, str::FromStr};

const LINE_FIELDS: &[&str] = &[
    "product_id",
    "description",
    "quantity",
    "unit",
    "unit_price",
    "tax_code",
    "tax_rate",
];

enum PatchOp {
    Update(Value),
    Remove,
}

fn parse_line_number(item: &Value, existing_len: usize) -> Result<usize> {
    if existing_len == 0 {
        return Err(bilibi_agent_api::invalid(
            "changes",
            "This document has no lines to update or remove.",
        ));
    }
    let Some(raw) = item.get("line_number").and_then(Value::as_i64) else {
        return Err(bilibi_agent_api::invalid(
            "changes",
            "Provide a positive 1-based line_number for update and remove changes.",
        ));
    };
    if raw < 1 || (raw as usize) > existing_len {
        return Err(bilibi_agent_api::invalid(
            "changes",
            format!("Line {raw} does not exist (this document has {existing_len} line(s))."),
        ));
    }
    Ok(raw as usize)
}

fn copy_existing_line(line: &Value) -> Value {
    let mut out = json!({
        "description": prepare::text(line, "description"),
        "quantity": prepare::text(line, "quantity"),
        "unit": prepare::text(line, "unit"),
        "unit_price": prepare::text(line, "unit_price"),
        "tax_code": line.get("tax_code").cloned().unwrap_or(Value::Null),
        "tax_rate": prepare::text(line, "tax_rate"),
    });
    if let Some(pid) = line["product_id"].as_i64().filter(|id| *id > 0) {
        out["product_id"] = json!(pid);
    }
    out
}

fn merge_line(existing: &Value, patch: &Value, catalog_mounted: bool) -> Result<(Value, bool)> {
    let mut out = copy_existing_line(existing);
    let old_product_id = existing["product_id"].as_i64().filter(|id| *id > 0);
    let mut switched_to_new_product = false;

    if let Some(raw_pid) = patch.get("product_id") {
        if raw_pid.is_null() {
            out["product_id"] = Value::Null;
        } else {
            let new_pid = prepare::integer(patch, "product_id")?;
            out["product_id"] = json!(new_pid);
            if Some(new_pid) != old_product_id {
                switched_to_new_product = true;
            }
        }
    }

    // When switching to a different product, clear product-derived defaults
    // that the caller did not explicitly supply so resolve_lines fills them
    // from the new product and its pricing tiers.
    if switched_to_new_product {
        if !patch.get("description").is_some_and(|v| !v.is_null()) {
            out["description"] = json!("");
        }
        if !patch.get("unit").is_some_and(|v| !v.is_null()) {
            out["unit"] = json!("");
        }
        if !patch.get("unit_price").is_some_and(|v| !v.is_null()) {
            out["unit_price"] = json!("");
        }
    }

    for field in ["description", "quantity", "unit", "tax_rate"] {
        if let Some(val) = patch.get(field) {
            out[field] = val.clone();
        }
    }
    if let Some(val) = patch.get("unit_price") {
        out["unit_price"] = if val.is_null() {
            json!("")
        } else {
            val.clone()
        };
    }
    if let Some(val) = patch.get("tax_code") {
        out["tax_code"] = val.clone();
    }

    let patch_has_code = patch.get("tax_code").is_some();
    let patch_has_rate = patch.get("tax_rate").is_some();
    let old_code = crate::tax::code_key(existing.get("tax_code").and_then(Value::as_str));
    let new_code = if patch_has_code {
        crate::tax::code_key(patch.get("tax_code").and_then(Value::as_str))
    } else {
        old_code.clone()
    };
    let code_changed = patch_has_code && new_code != old_code;
    let rate_supplied = patch
        .get("tax_rate")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.trim().is_empty());
    let rate_changed = if patch_has_rate {
        if !rate_supplied {
            true
        } else {
            let old_rate = Decimal::from_str(prepare::text(existing, "tax_rate"))
                .ok()
                .map(|d| d.normalize());
            let new_rate = Decimal::from_str(prepare::text(patch, "tax_rate"))
                .ok()
                .map(|d| d.normalize());
            old_rate != new_rate
        }
    } else {
        false
    };
    if code_changed && catalog_mounted && !rate_supplied {
        out["tax_rate"] = Value::Null;
    }
    Ok((out, !code_changed && !rate_changed))
}

fn apply_patch_changes(
    existing: &[Value],
    raw_changes: &[Value],
    catalog_mounted: bool,
) -> Result<(Vec<Value>, Vec<bool>)> {
    if raw_changes.is_empty() {
        return Err(bilibi_agent_api::invalid(
            "changes",
            "Provide at least one line change.",
        ));
    }
    if raw_changes.len() > 100 {
        return Err(bilibi_agent_api::invalid(
            "changes",
            "Provide up to 100 line changes.",
        ));
    }

    let mut targets: BTreeMap<usize, PatchOp> = BTreeMap::new();
    let mut adds: Vec<(Option<usize>, Value)> = Vec::new();

    for item in raw_changes {
        let Some(obj) = item.as_object() else {
            return Err(bilibi_agent_api::invalid(
                "changes",
                "Each line change must be an object.",
            ));
        };
        let action = prepare::text(item, "action");
        match action {
            "update" => {
                if item.get("insert_at").is_some_and(|v| !v.is_null()) {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        "insert_at is only valid when action is 'add'.",
                    ));
                }
                let line_number = parse_line_number(item, existing.len())?;
                if !LINE_FIELDS.iter().any(|field| obj.contains_key(*field)) {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        format!("Provide at least one field to update on line {line_number}."),
                    ));
                }
                if targets
                    .insert(line_number - 1, PatchOp::Update(item.clone()))
                    .is_some()
                {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        format!("Line {line_number} is targeted more than once in the same patch."),
                    ));
                }
            }
            "remove" => {
                if item.get("insert_at").is_some_and(|v| !v.is_null()) {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        "insert_at is only valid when action is 'add'.",
                    ));
                }
                if LINE_FIELDS.iter().any(|field| obj.contains_key(*field)) {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        "Remove changes take only action and line_number.",
                    ));
                }
                let line_number = parse_line_number(item, existing.len())?;
                if targets.insert(line_number - 1, PatchOp::Remove).is_some() {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        format!("Line {line_number} is targeted more than once in the same patch."),
                    ));
                }
            }
            "add" => {
                if item.get("line_number").is_some_and(|v| !v.is_null()) {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        "Use insert_at instead of line_number when adding a line.",
                    ));
                }
                let insert_at = match item.get("insert_at") {
                    None | Some(Value::Null) => None,
                    Some(raw) => {
                        let pos = raw.as_i64().filter(|n| *n >= 1).ok_or_else(|| {
                            bilibi_agent_api::invalid(
                                "changes",
                                "insert_at must be a positive line number.",
                            )
                        })?;
                        Some(pos as usize)
                    }
                };
                let mut new_line = serde_json::Map::new();
                for field in LINE_FIELDS {
                    if let Some(val) = obj.get(*field) {
                        if *field == "unit_price" && val.is_null() {
                            new_line.insert((*field).into(), json!(""));
                        } else {
                            new_line.insert((*field).into(), val.clone());
                        }
                    }
                }
                adds.push((insert_at, Value::Object(new_line)));
            }
            _ => {
                return Err(bilibi_agent_api::invalid(
                    "changes",
                    "Action must be 'add', 'update', or 'remove'.",
                ));
            }
        }
    }

    let mut merged = Vec::with_capacity(existing.len() + adds.len());
    let mut preserve_tax = Vec::with_capacity(existing.len() + adds.len());
    for (idx, line) in existing.iter().enumerate() {
        match targets.get(&idx) {
            Some(PatchOp::Remove) => {}
            Some(PatchOp::Update(patch)) => {
                let (updated, keep_tax) = merge_line(line, patch, catalog_mounted)?;
                merged.push(updated);
                preserve_tax.push(keep_tax);
            }
            None => {
                merged.push(copy_existing_line(line));
                preserve_tax.push(true);
            }
        }
    }

    for (insert_at, new_line) in adds {
        match insert_at {
            None => {
                merged.push(new_line);
                preserve_tax.push(false);
            }
            Some(pos) => {
                let max_pos = merged.len() + 1;
                if pos == 0 || pos > max_pos {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        format!(
                            "insert_at ({pos}) is out of range (must be between 1 and {max_pos})."
                        ),
                    ));
                }
                merged.insert(pos - 1, new_line);
                preserve_tax.insert(pos - 1, false);
            }
        }
    }

    if merged.len() > 100 {
        return Err(bilibi_agent_api::invalid(
            "changes",
            "A document can hold up to 100 lines.",
        ));
    }

    Ok((merged, preserve_tax))
}

pub(crate) fn validate_changes_shape(raw_changes: &[Value]) -> Result<()> {
    if raw_changes.is_empty() {
        return Err(bilibi_agent_api::invalid(
            "changes",
            "Provide at least one line change.",
        ));
    }
    if raw_changes.len() > 100 {
        return Err(bilibi_agent_api::invalid(
            "changes",
            "Provide up to 100 line changes.",
        ));
    }
    let mut seen = std::collections::BTreeSet::new();
    for item in raw_changes {
        let Some(obj) = item.as_object() else {
            return Err(bilibi_agent_api::invalid(
                "changes",
                "Each line change must be an object.",
            ));
        };
        match prepare::text(item, "action") {
            "update" => {
                if item.get("insert_at").is_some_and(|v| !v.is_null()) {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        "insert_at is only valid when action is 'add'.",
                    ));
                }
                let line_number = item
                    .get("line_number")
                    .and_then(Value::as_i64)
                    .filter(|n| *n >= 1)
                    .ok_or_else(|| {
                        bilibi_agent_api::invalid(
                            "changes",
                            "Provide a positive 1-based line_number for update and remove changes.",
                        )
                    })?;
                if !LINE_FIELDS.iter().any(|field| obj.contains_key(*field)) {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        format!("Provide at least one field to update on line {line_number}."),
                    ));
                }
                if !seen.insert(line_number) {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        format!("Line {line_number} is targeted more than once in the same patch."),
                    ));
                }
            }
            "remove" => {
                if item.get("insert_at").is_some_and(|v| !v.is_null()) {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        "insert_at is only valid when action is 'add'.",
                    ));
                }
                if LINE_FIELDS.iter().any(|field| obj.contains_key(*field)) {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        "Remove changes take only action and line_number.",
                    ));
                }
                let line_number = item
                    .get("line_number")
                    .and_then(Value::as_i64)
                    .filter(|n| *n >= 1)
                    .ok_or_else(|| {
                        bilibi_agent_api::invalid(
                            "changes",
                            "Provide a positive 1-based line_number for update and remove changes.",
                        )
                    })?;
                if !seen.insert(line_number) {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        format!("Line {line_number} is targeted more than once in the same patch."),
                    ));
                }
            }
            "add" => {
                if item.get("line_number").is_some_and(|v| !v.is_null()) {
                    return Err(bilibi_agent_api::invalid(
                        "changes",
                        "Use insert_at instead of line_number when adding a line.",
                    ));
                }
                if let Some(raw) = item.get("insert_at").filter(|v| !v.is_null()) {
                    if !raw.as_i64().is_some_and(|n| n >= 1) {
                        return Err(bilibi_agent_api::invalid(
                            "changes",
                            "insert_at must be a positive line number.",
                        ));
                    }
                }
            }
            _ => {
                return Err(bilibi_agent_api::invalid(
                    "changes",
                    "Action must be 'add', 'update', or 'remove'.",
                ));
            }
        }
    }
    Ok(())
}

async fn prepare_patch(
    c: &dyn OperationClient,
    scope: &Scope,
    kind: &str,
    v: &Value,
    tx: Option<&MutationTransaction<'_>>,
) -> Result<prepare::Prepared> {
    let co = prepare::integer(v, "company_id")?;
    let id = prepare::integer(v, "id")?;
    let old = store::get(c, scope.tenant(), co, kind, id)
        .await?
        .ok_or(Error::NotFound)?;
    if prepare::integer(v, "revision")? != old.revision {
        return Err(bilibi_agent_api::record_changed(old.revision));
    }
    if kind == "order" && crate::external::is_marked(&old) {
        return Err(crate::external::master("lines"));
    }
    if old.status != "draft" {
        return Err(bilibi_agent_api::invalid(
            "status",
            "Only draft documents can be edited.",
        ));
    }

    let raw_changes = v
        .get("changes")
        .and_then(Value::as_array)
        .ok_or_else(|| bilibi_agent_api::invalid("changes", "Provide at least one line change."))?;
    let existing_lines = old.facts["lines"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let svc = services()?;
    let (merged_input, preserve_tax) =
        apply_patch_changes(existing_lines, raw_changes, svc.ports.tax_codes_available())?;

    let sql = match tx {
        Some(tx) => tx.sql(),
        None => c.transaction().ok_or(bilibi_database::Error::Internal)?,
    };

    let curr = prepare::currency(
        sql,
        scope,
        prepare::text(&old.facts, "currency_code"),
        &svc.currencies,
    )
    .await?;
    let places = curr.minor_units;

    let (customer_kind, customer_id) =
        if let Some(cid) = old.facts["customer_id"].as_i64().filter(|id| *id > 0) {
            (prepare::text(&old.facts, "customer_kind").to_owned(), cid)
        } else {
            let customer = catalog::verify_customer(
                c,
                scope,
                co,
                &svc.records,
                &svc.parties,
                prepare::text(&old.facts, "customer_kind"),
                prepare::text(&old.facts, "customer_code"),
            )
            .await?;
            (customer.kind, customer.id)
        };

    let has_price_on = v.get("price_on").is_some_and(|x| !x.is_null());
    let price_on = if has_price_on {
        let val = prepare::text(v, "price_on");
        if val.is_empty() {
            prepare::today(c, scope, co).await?
        } else {
            prepare::date(v, "price_on")?
        }
    } else {
        let stored = prepare::text(&old.facts, "price_on");
        if stored.is_empty() {
            prepare::today(c, scope, co).await?
        } else {
            stored.to_owned()
        }
    };
    let _ = price_on
        .parse::<bilibi_product::Date>()
        .map_err(|_| bilibi_agent_api::invalid("price_on", "Choose a pricing date."))?;

    let (lines, subtotal, tax_total) = prepare::resolve_lines(
        c,
        sql,
        scope,
        co,
        &customer_kind,
        customer_id,
        &curr.code,
        places,
        &price_on,
        &merged_input,
        &svc.records,
        &svc.products,
        crate::tax::TaxContext {
            ports: &svc.ports,
            existing: crate::tax::ExistingLines::PerLine(preserve_tax),
        },
    )
    .await?;

    let mut facts = old.facts.clone();
    if has_price_on {
        facts["price_on"] = json!(price_on);
    }
    facts["lines"] = json!(lines);
    facts["subtotal"] = json!(prepare::money(subtotal, places).to_string());
    facts["tax_total"] = json!(prepare::money(tax_total, places).to_string());
    facts["total"] = json!(prepare::money(subtotal + tax_total, places).to_string());

    Ok(prepare::Prepared {
        company: co,
        kind: kind.into(),
        code: old.code.clone(),
        shipping: old.shipping.clone(),
        custom_fields: old.custom_fields.clone(),
        old: Some(old),
        facts,
        target: "draft".into(),
        reason: String::new(),
        quotation: None,
        assigns_currency: None,
        external: None,
    })
}

pub(crate) async fn commit(
    tx: &mut MutationTransaction<'_>,
    s: &Scope,
    kind: &str,
    v: &Value,
) -> Result<Record> {
    let company = prepare::integer(v, "company_id")?;
    crate::authorize(tx.sql(), s, company, MANAGE).await?;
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
    let p = prepare_patch(tx.sql(), s, kind, v, Some(tx)).await?;
    store::apply(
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
        None,
    )
    .await
    .map_err(Into::into)
}

struct PatchLinesWrite(&'static str);

impl WriteHandler for PatchLinesWrite {
    fn accepts_references(&self) -> &'static [(&'static str, &'static str)] {
        match self.0 {
            "quotation" => &[("id", records::QUOTATION_KIND)],
            "order" => &[("id", records::ORDER_KIND)],
            _ => &[],
        }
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
            let company = prepare::integer(v, "company_id")?;
            crate::authorize(c, s, company, MANAGE).await?;
            bilibi_company::preview_writable_company(c, company, "company_id")?;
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
            Ok(prepare_patch(c, s, self.0, v, None).await?.review().into())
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
            Ok(
                plan_refs::preview_dependent_patch_lines(c, s, self.0, v, references)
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
        Box::pin(async move {
            let record = commit(tx, s, self.0, v).await?;
            Ok(json!({
                "id": record.id,
                "number": record.code,
                "record": record.snapshot(),
            })
            .into())
        })
    }
}

fn schema(kind: &str) -> Value {
    let doc = if kind == "quotation" {
        "quotation"
    } else {
        "sales order"
    };
    json!({
        "type": "object",
        "required": ["company_id", "id", "revision", "changes"],
        "properties": {
            "company_id": {"type": "integer", "minimum": 1},
            "id": {"type": "integer", "minimum": 1},
            "revision": {"type": "integer", "minimum": 1},
            "price_on": {
                "type": "string",
                "maxLength": 10,
                "nullable": true,
                "description": "Optional YYYY-MM-DD pricing date used when resolving a product's unit_price on added or re-priced lines. Omit to use the document's existing price_on."
            },
            "changes": {
                "type": "array",
                "description": format!("One or more line edits applied against the draft {doc}'s current 1-based line_number values. Untouched lines stay unchanged."),
                "items": {
                    "type": "object",
                    "required": ["action"],
                    "properties": {
                        "action": {
                            "type": "string",
                            "enum": ["add", "update", "remove"],
                            "description": "'add' appends a new line (or inserts at insert_at); 'update' patches only the supplied fields on line_number while preserving all other fields; 'remove' deletes line_number."
                        },
                        "line_number": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "1-based line number of the existing line to update or remove (required for 'update' and 'remove'; omit for 'add')."
                        },
                        "insert_at": {
                            "type": "integer",
                            "minimum": 1,
                            "description": "Optional 1-based position where an 'add' line is inserted (omit to append at the end)."
                        },
                        "product_id": {
                            "type": "integer",
                            "minimum": 1,
                            "nullable": true,
                            "description": "Core product ID. On 'update', omit to keep the existing product_id, pass an integer to switch products, or pass null to unlink the product."
                        },
                        "description": {"type": "string", "maxLength": 500},
                        "quantity": {"type": "string", "maxLength": 30},
                        "unit": {"type": "string", "maxLength": 80},
                        "unit_price": {
                            "type": "string",
                            "maxLength": 30,
                            "nullable": true,
                            "description": "Unit price with up to 4 decimals, finer than the currency when needed (12.50 per 1000 is \"0.0125\"); it is kept as entered and only line amounts round. Omit on 'update' to keep the existing unit_price; pass null on a product line to re-resolve from customer price tiers or Core product prices."
                        },
                        "tax_code": {
                            "type": "string",
                            "maxLength": 50,
                            "nullable": true,
                            "description": "Company tax code (see commerce.sales.tax_codes.list when tax codes are installed). Omit on 'update' to keep the existing tax_code; pass NONE or null for 0% tax."
                        },
                        "tax_rate": {
                            "type": "string",
                            "maxLength": 30,
                            "nullable": true,
                            "description": "Tax percentage (0 to 100). Optional when tax codes are installed: omit on 'add' or when changing tax_code to auto-fill from the matched tax_code (or 0 for NONE/blank)."
                        }
                    }
                }
            }
        }
    })
}

pub(crate) const QUOTATION_OPERATION: Operation = Operation {
    key: "commerce.sales.quotation.patch_lines",
    title: "Patch lines on a draft quotation",
    summary: "Add, update, or remove individual lines on a draft quotation by 1-based line_number without resending untouched lines. Preserves all omitted fields (including product_id) on updated lines and recalculates totals atomically under the document's revision.",
    keywords: &[
        "sales",
        "commerce",
        "quotation",
        "quote",
        "line",
        "lines",
        "patch",
        "edit",
        "add",
        "remove",
        "update",
        "quantity",
        "price",
    ],
    capability: MANAGE,
    input: || schema("quotation"),
    output: || crate::operations::output_schema("quotation.patch_lines"),
    handler: Handler::SafeWrite(&PatchLinesWrite("quotation")),
    channels: Channels::Every,
    step_up: &[],
};

pub(crate) const ORDER_OPERATION: Operation = Operation {
    key: "commerce.sales.order.patch_lines",
    title: "Patch lines on a draft sales order",
    summary: "Add, update, or remove individual lines on a draft sales order by 1-based line_number without resending untouched lines. Preserves all omitted fields (including product_id) on updated lines and recalculates totals atomically under the document's revision.",
    keywords: &[
        "sales",
        "commerce",
        "order",
        "line",
        "lines",
        "patch",
        "edit",
        "add",
        "remove",
        "update",
        "quantity",
        "price",
    ],
    capability: MANAGE,
    input: || schema("order"),
    output: || crate::operations::output_schema("order.patch_lines"),
    handler: Handler::SafeWrite(&PatchLinesWrite("order")),
    channels: Channels::Every,
    step_up: &[],
};
