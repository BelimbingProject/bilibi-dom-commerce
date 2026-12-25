//! Same-plan `$ref` chaining and user-facing `number` lookup for sales documents.
use crate::{
    catalog, custom, duplicate, line_patch, operations::services, prepare, records, shipping,
    store, transitions, Record, CONFIRM, MANAGE,
};
use bilibi_agent_api::{Error, OperationClient, PlanReferences, Result};
use bilibi_tenancy::Scope;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

const REF_REVISION: &str = "commerce.sales.ref_revision";
const REF_STATUS: &str = "commerce.sales.ref_status";
const REF_CONVERTED: &str = "commerce.sales.ref_converted";

const STATUS_TABLE: &[&str] = &[
    "draft",
    "sent",
    "accepted",
    "rejected",
    "expired",
    "confirmed",
    "cancelled",
    "shipped",
    "delivered",
    "received",
    "finished",
];

fn status_code(status: &str) -> Option<i64> {
    STATUS_TABLE
        .iter()
        .position(|s| *s == status)
        .map(|i| i as i64)
}

fn tracked_revision(c: &dyn OperationClient, step: i64) -> i64 {
    c.preview_links(REF_REVISION, step)
        .into_iter()
        .filter_map(|(rev, active)| active.then_some(rev))
        .max()
        .unwrap_or(1)
}

fn tracked_status(c: &dyn OperationClient, step: i64) -> &'static str {
    c.preview_links(REF_STATUS, step)
        .into_iter()
        .filter_map(|(code, active)| active.then_some(code))
        .max()
        .and_then(|code| usize::try_from(code).ok())
        .and_then(|idx| STATUS_TABLE.get(idx).copied())
        .unwrap_or("draft")
}

fn set_tracked_state(
    c: &dyn OperationClient,
    step: i64,
    new_rev: i64,
    old_status: &str,
    new_status: &str,
) {
    c.set_preview_link(REF_REVISION, step, new_rev, true);
    if old_status != new_status {
        if let Some(old_code) = status_code(old_status) {
            c.set_preview_link(REF_STATUS, step, old_code, false);
        }
        if let Some(new_code) = status_code(new_status) {
            c.set_preview_link(REF_STATUS, step, new_code, true);
        }
    }
}

fn ref_step(v: &Value, field: &str) -> Result<i64> {
    v.get(field)
        .and_then(|x| x.get("$ref"))
        .and_then(Value::as_str)
        .and_then(|s| s.strip_suffix(".id"))
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|step| *step >= 1)
        .ok_or_else(|| bilibi_agent_api::invalid(field, "Choose a valid record reference."))
}

/// Parse a user-facing document number string, accepting an optional leading `#`
/// (e.g. `"2"` or `"#2"`).
pub(crate) fn parse_number(raw: &str) -> Result<i64> {
    let trimmed = raw.trim();
    let digits = trimmed.strip_prefix('#').map_or(trimmed, str::trim);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bilibi_agent_api::invalid(
            "number",
            "Enter a positive document number (for example \"2\" or \"#2\").",
        ));
    }
    digits
        .parse::<i64>()
        .ok()
        .filter(|n| *n >= 1)
        .ok_or_else(|| {
            bilibi_agent_api::invalid(
                "number",
                "Enter a positive document number (for example \"2\" or \"#2\").",
            )
        })
}

/// Resolve an existing sales document by either `id` or user-facing `number`
/// within `(tenant_id, company_id, kind)`. Refuses missing or dual identifiers.
pub(crate) async fn resolve_document(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    kind: &str,
    v: &Value,
) -> Result<Record> {
    let has_id = v.get("id").is_some_and(|x| !x.is_null());
    let has_number = v.get("number").is_some_and(|x| !x.is_null());
    if has_id && has_number {
        return Err(bilibi_agent_api::invalid(
            "id",
            "Choose a document by its id or its number, not both.",
        ));
    }
    if has_id {
        let id = prepare::integer(v, "id")?;
        return store::get(c, tenant, company, kind, id)
            .await?
            .ok_or(Error::NotFound);
    }
    if has_number {
        let raw = v.get("number").and_then(Value::as_str).ok_or_else(|| {
            bilibi_agent_api::invalid(
                "number",
                "Enter a positive document number (for example \"2\" or \"#2\").",
            )
        })?;
        let number = parse_number(raw)?;
        return store::get_by_number(c, tenant, company, kind, number)
            .await?
            .ok_or(Error::NotFound);
    }
    Err(bilibi_agent_api::invalid(
        "id",
        "Provide either id or number.",
    ))
}

/// `$ref` endpoints accepted by each `Write` action in `operations.rs`.
pub(crate) fn accepts_for(action: &str) -> &'static [(&'static str, &'static str)] {
    match action {
        "quotation.update" | "quotation.transition" => &[("id", records::QUOTATION_KIND)],
        "order.create" => &[("quotation_id", records::QUOTATION_KIND)],
        "order.update" | "order.update_shipping" | "order.transition" => {
            &[("id", records::ORDER_KIND)]
        }
        "delivery.create" | "return.create" => &[("order_id", records::ORDER_KIND)],
        "delivery.update" | "delivery.transition" => &[("id", records::DELIVERY_KIND)],
        "return.transition" => &[("id", records::RETURN_KIND)],
        _ => &[],
    }
}

async fn check_company(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    field: &str,
) -> Result<()> {
    bilibi_company::preview_writable_company(c, company, field)?;
    let row = c
        .query_opt(
            "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR NO KEY UPDATE",
            &[&s.tenant(), &company],
        )
        .await?
        .ok_or(Error::NotFound)?;
    if row.get::<_, String>(0) == "archived" {
        return Err(bilibi_agent_api::invalid(
            field,
            "This company is archived; nothing in it can change.",
        ));
    }
    Ok(())
}

fn validate_order_lines_shape(v: &Value) -> Result<()> {
    let Some(selected) = v.get("lines").filter(|x| !x.is_null()) else {
        return Ok(());
    };
    let requests = selected
        .as_array()
        .filter(|a| !a.is_empty() && a.len() <= 100)
        .ok_or_else(|| {
            bilibi_agent_api::invalid("lines", "Choose between 1 and 100 order lines.")
        })?;
    let mut seen = BTreeSet::new();
    for request in requests {
        let n = prepare::integer(request, "order_line_number")?;
        if !seen.insert(n) {
            return Err(bilibi_agent_api::invalid(
                "lines",
                "Choose each order line only once.",
            ));
        }
        let _ = prepare::decimal(request, "quantity", true)?;
    }
    Ok(())
}

/// Deterministic preview for a `Write` operation whose target or parent ID
/// comes from an earlier step in the same plan via `{"$ref": "N.id"}`.
pub(crate) async fn preview_dependent_write(
    c: &dyn OperationClient,
    s: &Scope,
    action: &str,
    v: &Value,
    references: &PlanReferences,
) -> Result<Value> {
    references.require(accepts_for(action))?;
    let company = prepare::integer(v, "company_id")?;
    crate::authorize(c, s, company, MANAGE).await?;
    if action == "order.transition" && prepare::text(v, "status") == "confirmed" {
        crate::authorize(c, s, company, CONFIRM).await?;
    }
    check_company(c, s, company, "company_id").await?;

    let kind = if action.starts_with("quotation") {
        "quotation"
    } else if action.starts_with("delivery") {
        "delivery"
    } else if action.starts_with("return") {
        "return"
    } else {
        "order"
    };

    if action.ends_with("transition") {
        return preview_dependent_transition(c, s, company, kind, v).await;
    }
    match action {
        "order.create" => preview_dependent_order_create(c, s, company, v).await,
        "delivery.create" => preview_dependent_delivery_create(c, s, company, v),
        "delivery.update" => preview_dependent_delivery_update(c, company, v),
        "return.create" => preview_dependent_return_create(c, company, v),
        "order.update_shipping" => preview_dependent_update_shipping(c, company, v),
        "quotation.update" | "order.update" => {
            preview_dependent_update(c, s, company, kind, v).await
        }
        _ => Err(bilibi_database::Error::Invalid.into()),
    }
}

async fn preview_dependent_transition(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    kind: &str,
    v: &Value,
) -> Result<Value> {
    if v.get("number").is_some_and(|x| !x.is_null()) {
        return Err(bilibi_agent_api::invalid(
            "id",
            "Choose a document by its id or its number, not both.",
        ));
    }
    let step = ref_step(v, "id")?;
    let expected_rev = prepare::integer(v, "revision")?;
    let current_rev = tracked_revision(c, step);
    if expected_rev != current_rev {
        return Err(bilibi_agent_api::record_changed(current_rev));
    }
    let current_status = tracked_status(c, step);
    let to = prepare::required(v, "status", 20)?;
    match kind {
        "quotation" => {
            let today = prepare::today(c, s, company).await?;
            transitions::check_quotation(current_status, &to, &today, &today)?;
        }
        "order" => transitions::check_order(current_status, &to)?,
        "delivery" => transitions::check_delivery(current_status, &to)?,
        "return" => transitions::check_return(current_status, &to)?,
        _ => return Err(bilibi_database::Error::Invalid.into()),
    }
    let needs_reason = to == "cancelled" || (kind == "quotation" && to == "rejected");
    let reason = if needs_reason {
        prepare::required(v, "reason", 500)?
    } else {
        let r = prepare::text(v, "reason").to_owned();
        if r.chars().count() > 500 {
            return Err(bilibi_agent_api::invalid(
                "reason",
                "Use up to 500 characters.",
            ));
        }
        r
    };
    let next_rev = current_rev + 1;
    set_tracked_state(c, step, next_rev, current_status, &to);
    Ok(json!({
        "company_id": company,
        "kind": kind,
        "from_status": current_status,
        "status": to,
        "revision": next_rev,
        "reason": reason,
    }))
}

async fn preview_dependent_order_create(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    v: &Value,
) -> Result<Value> {
    crate::external::refuse_quotation_order(v)?;
    if v["quotation_number"].as_i64().is_some() {
        return Err(bilibi_agent_api::invalid(
            "quotation_id",
            "Choose a quotation by its ID or its number, not both.",
        ));
    }
    if v.get("customer_code").is_some_and(|x| !x.is_null())
        || v.get("lines").is_some_and(|x| !x.is_null())
    {
        return Err(bilibi_agent_api::invalid(
            "quotation_id",
            "An order from a quotation uses that quotation's customer and lines. Remove the customer and lines, or clear the quotation.",
        ));
    }
    let step = ref_step(v, "quotation_id")?;
    if tracked_status(c, step) != "accepted" {
        return Err(bilibi_agent_api::invalid(
            "quotation_id",
            "Choose an accepted quotation.",
        ));
    }
    let step_key = step.to_string();
    if c.preview_value_reserved(REF_CONVERTED, &step_key) {
        return Err(bilibi_agent_api::invalid(
            "quotation_id",
            "A sales order already exists for this quotation.",
        ));
    }
    if prepare::text(v, "reference").chars().count() > 200 {
        return Err(bilibi_agent_api::invalid(
            "reference",
            "Use up to 200 characters.",
        ));
    }
    let mut facts = json!({});
    prepare::apply_terms(c, s.tenant(), company, v, &mut facts, None, None).await?;
    let ship = if let Some(patch) = v.get("shipping") {
        shipping::merge(&json!({}), patch)?
    } else {
        json!({})
    };
    let sql = c.transaction().ok_or(bilibi_database::Error::Internal)?;
    let svc = services()?;
    let patch = v
        .get("custom")
        .map(custom::parse_pairs)
        .transpose()?
        .unwrap_or_default();
    let custom_fields = custom::validate_and_merge(
        &svc.custom_fields,
        sql,
        None,
        s,
        "order",
        &patch,
        &Map::new(),
    )
    .await?;
    c.reserve_preview_value(REF_CONVERTED, &step_key);
    Ok(json!({
        "company_id": company,
        "kind": "order",
        "status": "draft",
        "reference": prepare::text(v, "reference"),
        "shipping": ship,
        "custom_fields": custom_fields,
    }))
}

fn preview_dependent_delivery_create(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    v: &Value,
) -> Result<Value> {
    if v["order_number"].as_i64().is_some() {
        return Err(bilibi_agent_api::invalid(
            "order_id",
            "Choose an order by its ID or its number, not both.",
        ));
    }
    let step = ref_step(v, "order_id")?;
    if tracked_status(c, step) != "confirmed" {
        return Err(bilibi_agent_api::invalid(
            "order_id",
            "Choose a confirmed sales order.",
        ));
    }
    let _ = crate::external::read_mark(v)?;
    if v.get("status").is_some() {
        return Err(bilibi_agent_api::invalid(
            "status",
            "A delivery is saved as a draft. The data load finishes it.",
        ));
    }
    validate_order_lines_shape(v)?;
    crate::delivery::validate_request_lots(company, v)?;
    let packing_chunk_val = v.get("packing_chunk").filter(|x| !x.is_null());
    match (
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
            let _ = prepare::integer(v, "packing_list_id")?;
            let _ = prepare::required(v, "packing_number", 64)?;
            if packing_chunk_val.is_some() {
                let _ = prepare::integer(v, "packing_chunk")?;
            }
        }
    }
    let ship_to = prepare::text(v, "ship_to");
    if !ship_to.is_empty() {
        let _ = prepare::required(v, "ship_to", 1600)?;
    }
    let reference = prepare::text(v, "reference");
    if reference.chars().count() > 200 {
        return Err(bilibi_agent_api::invalid(
            "reference",
            "Use up to 200 characters.",
        ));
    }
    Ok(json!({
        "company_id": company,
        "kind": "delivery",
        "status": "draft",
        "ship_to": ship_to,
        "reference": reference,
    }))
}

fn preview_dependent_delivery_update(
    c: &dyn OperationClient,
    company: i64,
    v: &Value,
) -> Result<Value> {
    let step = ref_step(v, "id")?;
    let expected_rev = prepare::integer(v, "revision")?;
    let current_rev = tracked_revision(c, step);
    if expected_rev != current_rev {
        return Err(bilibi_agent_api::record_changed(current_rev));
    }
    let current_status = tracked_status(c, step);
    if !matches!(current_status, "draft" | "shipped") {
        return Err(bilibi_agent_api::invalid(
            "status",
            "Lots can only be changed before the delivery order is marked delivered.",
        ));
    }
    crate::external::refuse_fields(v, "delivery.update")?;
    crate::delivery::validate_update_shape(company, v, None)?;
    let next_rev = current_rev + 1;
    set_tracked_state(c, step, next_rev, current_status, current_status);
    Ok(json!({
        "company_id": company,
        "kind": "delivery",
        "status": current_status,
        "revision": next_rev,
        "lines": v["lines"],
    }))
}

fn preview_dependent_return_create(
    c: &dyn OperationClient,
    company: i64,
    v: &Value,
) -> Result<Value> {
    if v["order_number"].as_i64().is_some() {
        return Err(bilibi_agent_api::invalid(
            "order_id",
            "Choose an order by its ID or its number, not both.",
        ));
    }
    let step = ref_step(v, "order_id")?;
    if tracked_status(c, step) != "confirmed" {
        return Err(bilibi_agent_api::invalid(
            "order_id",
            "Choose a confirmed sales order.",
        ));
    }
    validate_order_lines_shape(v)?;
    let reference = prepare::text(v, "reference");
    if reference.chars().count() > 200 {
        return Err(bilibi_agent_api::invalid(
            "reference",
            "Use up to 200 characters.",
        ));
    }
    let reason = prepare::text(v, "reason");
    if reason.chars().count() > 500 {
        return Err(bilibi_agent_api::invalid(
            "reason",
            "Use up to 500 characters.",
        ));
    }
    Ok(json!({
        "company_id": company,
        "kind": "return",
        "status": "draft",
        "reference": reference,
        "reason": reason,
    }))
}

fn preview_dependent_update_shipping(
    c: &dyn OperationClient,
    company: i64,
    v: &Value,
) -> Result<Value> {
    let step = ref_step(v, "id")?;
    let expected_rev = prepare::integer(v, "revision")?;
    let current_rev = tracked_revision(c, step);
    if expected_rev != current_rev {
        return Err(bilibi_agent_api::record_changed(current_rev));
    }
    let current_status = tracked_status(c, step);
    shipping::check_editable_status(current_status)?;
    let ship = shipping::merge(&json!({}), v)?;
    let next_rev = current_rev + 1;
    set_tracked_state(c, step, next_rev, current_status, current_status);
    Ok(json!({
        "company_id": company,
        "kind": "order",
        "status": current_status,
        "revision": next_rev,
        "shipping": ship,
    }))
}

async fn preview_dependent_update(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    kind: &str,
    v: &Value,
) -> Result<Value> {
    let step = ref_step(v, "id")?;
    let expected_rev = prepare::integer(v, "revision")?;
    let current_rev = tracked_revision(c, step);
    if expected_rev != current_rev {
        return Err(bilibi_agent_api::record_changed(current_rev));
    }
    let current_status = tracked_status(c, step);
    if current_status != "draft" {
        return Err(bilibi_agent_api::invalid(
            "status",
            "Only draft documents can be edited.",
        ));
    }
    let sql = c.transaction().ok_or(bilibi_database::Error::Internal)?;
    let svc = services()?;
    if v.get("customer_kind").is_some_and(|x| !x.is_null())
        && v.get("customer_code").is_some_and(|x| !x.is_null())
    {
        let ck = prepare::required(v, "customer_kind", 20)?;
        let cc = prepare::required(v, "customer_code", 255)?;
        let _ =
            catalog::verify_customer(c, s, company, &svc.records, &svc.parties, &ck, &cc).await?;
    }
    if v.get("currency_code").is_some_and(|x| !x.is_null()) {
        let _ =
            prepare::currency(sql, s, prepare::text(v, "currency_code"), &svc.currencies).await?;
    }
    if v.get("price_on").is_some_and(|x| !x.is_null()) && !prepare::text(v, "price_on").is_empty() {
        let price_on = prepare::date(v, "price_on")?;
        let _ = price_on
            .parse::<bilibi_product::Date>()
            .map_err(|_| bilibi_agent_api::invalid("price_on", "Choose a pricing date."))?;
    }
    if kind == "quotation" && v.get("valid_until").is_some_and(|x| !x.is_null()) {
        let d = prepare::date(v, "valid_until")?;
        if d < prepare::today(c, s, company).await? {
            return Err(bilibi_agent_api::invalid(
                "valid_until",
                "Choose today or a later date.",
            ));
        }
    }
    if let Some(raw_ref) = v.get("reference").filter(|x| !x.is_null()) {
        if raw_ref.as_str().unwrap_or_default().trim().chars().count() > 200 {
            return Err(bilibi_agent_api::invalid(
                "reference",
                "Use up to 200 characters.",
            ));
        }
    }
    if let Some(raw_lines) = v.get("lines").filter(|x| !x.is_null()) {
        let _ = raw_lines
            .as_array()
            .filter(|a| a.len() <= 100)
            .ok_or_else(|| bilibi_agent_api::invalid("lines", "Use up to 100 lines."))?;
    }
    let mut facts = json!({});
    prepare::apply_terms(c, s.tenant(), company, v, &mut facts, None, None).await?;
    if kind == "order" {
        if let Some(patch) = v.get("shipping") {
            let _ = shipping::merge(&json!({}), patch)?;
        }
    }
    if let Some(raw_custom) = v.get("custom") {
        let patch = custom::parse_pairs(raw_custom)?;
        let _ =
            custom::validate_and_merge(&svc.custom_fields, sql, None, s, kind, &patch, &Map::new())
                .await?;
    }
    let next_rev = current_rev + 1;
    set_tracked_state(c, step, next_rev, current_status, current_status);
    Ok(json!({
        "company_id": company,
        "kind": kind,
        "status": "draft",
        "revision": next_rev,
    }))
}

/// Deterministic preview for `quotation.patch_lines` / `order.patch_lines`
/// targeting an earlier step's new document via `{"$ref": "N.id"}`.
pub(crate) async fn preview_dependent_patch_lines(
    c: &dyn OperationClient,
    s: &Scope,
    kind: &str,
    v: &Value,
    references: &PlanReferences,
) -> Result<Value> {
    let allowed = if kind == "quotation" {
        &[("id", records::QUOTATION_KIND)][..]
    } else {
        &[("id", records::ORDER_KIND)][..]
    };
    references.require(allowed)?;
    let company = prepare::integer(v, "company_id")?;
    crate::authorize(c, s, company, MANAGE).await?;
    check_company(c, s, company, "company_id").await?;

    let step = ref_step(v, "id")?;
    let expected_rev = prepare::integer(v, "revision")?;
    let current_rev = tracked_revision(c, step);
    if expected_rev != current_rev {
        return Err(bilibi_agent_api::record_changed(current_rev));
    }
    let current_status = tracked_status(c, step);
    if current_status != "draft" {
        return Err(bilibi_agent_api::invalid(
            "status",
            "Only draft documents can be edited.",
        ));
    }
    if v.get("price_on").is_some_and(|x| !x.is_null()) && !prepare::text(v, "price_on").is_empty() {
        let price_on = prepare::date(v, "price_on")?;
        let _ = price_on
            .parse::<bilibi_product::Date>()
            .map_err(|_| bilibi_agent_api::invalid("price_on", "Choose a pricing date."))?;
    }
    let raw_changes = v
        .get("changes")
        .and_then(Value::as_array)
        .ok_or_else(|| bilibi_agent_api::invalid("changes", "Provide at least one line change."))?;
    line_patch::validate_changes_shape(raw_changes)?;
    let next_rev = current_rev + 1;
    set_tracked_state(c, step, next_rev, current_status, current_status);
    Ok(json!({
        "company_id": company,
        "kind": kind,
        "status": "draft",
        "revision": next_rev,
        "change_count": raw_changes.len(),
    }))
}

/// Deterministic preview for `quotation.duplicate` or `order.copy_to_quotation`
/// targeting an earlier step's new quotation or order via `{"$ref": "N.id"}`.
pub(crate) async fn preview_dependent_duplicate(
    c: &dyn OperationClient,
    s: &Scope,
    source_record_kind: &'static str,
    v: &Value,
    references: &PlanReferences,
) -> Result<Value> {
    references.require(&[("id", source_record_kind)])?;
    let _ = ref_step(v, "id")?;
    let (source_company, dest_company, has_target) = duplicate::parse_companies(v)?;
    let dest_field = if has_target {
        "target_company_id"
    } else {
        "company_id"
    };
    duplicate::authorize_source(c, s, source_company).await?;
    duplicate::authorize_target(c, s, dest_company, has_target).await?;
    check_company(c, s, dest_company, dest_field).await?;

    let has_id = v.get("customer_id").is_some_and(|x| !x.is_null());
    let has_code = v.get("customer_code").is_some_and(|x| !x.is_null());
    if has_id && has_code {
        return Err(bilibi_agent_api::invalid(
            "customer_id",
            "Choose a customer by customer_id or customer_code, not both.",
        ));
    }
    let today_str = prepare::today(c, s, dest_company).await?;
    if v.get("price_on").is_some_and(|x| !x.is_null()) && !prepare::text(v, "price_on").is_empty() {
        let price_on = prepare::date(v, "price_on")?;
        let _ = price_on
            .parse::<bilibi_product::Date>()
            .map_err(|_| bilibi_agent_api::invalid("price_on", "Choose a pricing date."))?;
    }
    if v.get("valid_until").is_some_and(|x| !x.is_null()) {
        let d = prepare::date(v, "valid_until")?;
        if d < today_str {
            return Err(bilibi_agent_api::invalid(
                "valid_until",
                "Choose today or a later date.",
            ));
        }
    }
    if v.get("reference").is_some_and(|x| !x.is_null()) {
        let _ = prepare::optional_text(v, "reference", 200)?;
    }
    let mut facts = json!({});
    prepare::apply_terms(c, s.tenant(), dest_company, v, &mut facts, None, None).await?;
    if let Some(raw_custom) = v.get("custom") {
        let sql = c.transaction().ok_or(bilibi_database::Error::Internal)?;
        let svc = services()?;
        let patch = custom::parse_pairs(raw_custom)?;
        let _ = custom::validate_and_merge(
            &svc.custom_fields,
            sql,
            None,
            s,
            "quotation",
            &patch,
            &Map::new(),
        )
        .await?;
    }
    Ok(json!({
        "company_id": dest_company,
        "kind": "quotation",
        "status": "draft",
    }))
}
