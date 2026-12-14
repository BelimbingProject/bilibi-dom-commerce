//! Operation contracts for company-maintained trade catalogs: Incoterms,
//! payment terms, customer price groups and customer/group price tiers.
use crate::{
    catalog,
    operations::services,
    prepare::{integer, required, text},
    MANAGE, MODULE, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Error, Handler, Operation, OperationClient, OperationFuture,
    ReadHandler, WriteHandler, DEFINITIONS,
};
use bilibi_database::MutationTransaction;
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

struct CatalogRead(&'static str);
impl ReadHandler for CatalogRead {
    fn owner(&self) -> &'static str {
        MODULE
    }
    fn call<'a>(
        &'a self,
        c: &'a dyn OperationClient,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = integer(v, "company_id")?;
            crate::authorize(c, s, company, VIEW).await?;
            let include_inactive = v
                .get("include_inactive")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let out = match self.0 {
                "incoterm.list" => {
                    let items =
                        catalog::list_incoterms(c, s.tenant(), company, include_inactive).await?;
                    json!({ "items": items.iter().map(catalog::Incoterm::json).collect::<Vec<_>>() })
                }
                "payment_term.list" => {
                    let items =
                        catalog::list_payment_terms(c, s.tenant(), company, include_inactive)
                            .await?;
                    json!({ "items": items.iter().map(catalog::PaymentTerm::json).collect::<Vec<_>>() })
                }
                "customer_group.list" => {
                    let items =
                        catalog::list_customer_groups(c, s.tenant(), company, include_inactive)
                            .await?;
                    json!({ "items": items.iter().map(catalog::CustomerGroup::json).collect::<Vec<_>>() })
                }
                "price_tier.list" => {
                    let product_id = v.get("product_id").and_then(Value::as_i64);
                    let currency = text(v, "currency_code");
                    let items = catalog::list_price_tiers(
                        c,
                        s.tenant(),
                        company,
                        product_id,
                        currency,
                        include_inactive,
                    )
                    .await?;
                    json!({ "items": items.iter().map(catalog::PriceTier::json).collect::<Vec<_>>() })
                }
                _ => return Err(Error::NotFound),
            };
            Ok(out.into())
        })
    }
}

struct CatalogWrite(&'static str);
impl CatalogWrite {
    async fn check_company(
        &self,
        c: &dyn OperationClient,
        s: &Scope,
        company: i64,
    ) -> bilibi_agent_api::Result<()> {
        crate::authorize(c, s, company, MANAGE).await?;
        let row = c
            .query_opt(
                "SELECT status FROM companies WHERE tenant_id=$1 AND id=$2 AND deleted_at IS NULL FOR NO KEY UPDATE",
                &[&s.tenant(), &company],
            )
            .await?
            .ok_or(Error::NotFound)?;
        if row.get::<_, String>(0) == "archived" {
            return Err(bilibi_agent_api::invalid(
                "company_id",
                "This company is archived; nothing in it can change.",
            ));
        }
        Ok(())
    }
}
impl WriteHandler for CatalogWrite {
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
            let company = integer(v, "company_id")?;
            self.check_company(c, s, company).await?;
            let svc = services()?;
            let out = match self.0 {
                "incoterm.save" => {
                    let (next, prev) = catalog::preview_save_incoterm(c, s, company, v).await?;
                    json!({"company_id": company, "before": prev.as_ref().map(catalog::Incoterm::json), "after": next.json()})
                }
                "incoterm.set_active" => {
                    let code = required(v, "code", 32)?;
                    let active = v.get("active").and_then(Value::as_bool).ok_or_else(|| {
                        bilibi_agent_api::invalid("active", "Choose active or inactive.")
                    })?;
                    let existing = catalog::get_incoterm(c, s.tenant(), company, &code)
                        .await?
                        .ok_or(Error::NotFound)?;
                    if let Some(rev) = v.get("revision").and_then(Value::as_i64) {
                        if rev != existing.revision {
                            return Err(bilibi_agent_api::record_changed(existing.revision));
                        }
                    }
                    json!({"company_id": company, "code": existing.code, "active": active})
                }
                "payment_term.create" => {
                    let (code, desc, rule_kind, net_days) =
                        catalog::preview_create_payment_term(c, s, company, v).await?;
                    json!({"company_id": company, "code": code, "description": desc, "rule_kind": rule_kind, "net_days": net_days})
                }
                "payment_term.update" => {
                    let (old, desc, rule_kind, net_days, active) =
                        catalog::preview_update_payment_term(c, s, company, v).await?;
                    json!({"company_id": company, "before": old.json(), "description": desc, "rule_kind": rule_kind, "net_days": net_days, "active": active})
                }
                "payment_term.set_active" => {
                    let active = v.get("active").and_then(Value::as_bool).ok_or_else(|| {
                        bilibi_agent_api::invalid("active", "Choose active or inactive.")
                    })?;
                    let mut patch = v.clone();
                    patch["active"] = json!(active);
                    let (old, _, _, _, active) =
                        catalog::preview_update_payment_term(c, s, company, &patch).await?;
                    json!({"company_id": company, "id": old.id, "code": old.code, "active": active})
                }
                "customer_group.create" => {
                    let (code, name) = catalog::preview_create_group(c, s, company, v).await?;
                    json!({"company_id": company, "code": code, "name": name})
                }
                "customer_group.update" => {
                    let (old, name, active) =
                        catalog::preview_update_group(c, s, company, v).await?;
                    json!({"company_id": company, "before": old.json(), "name": name, "active": active})
                }
                "customer_group.assign" => {
                    let (group, ck, cid, ccode) = catalog::preview_assign_member(
                        c,
                        s,
                        company,
                        v,
                        &svc.records,
                        &svc.parties,
                    )
                    .await?;
                    json!({"company_id": company, "group_id": group.id, "group_code": group.code, "customer_kind": ck, "customer_id": cid, "customer_code": ccode})
                }
                "customer_group.remove_member" => {
                    let group_id = integer(v, "group_id")?;
                    let ck = required(v, "customer_kind", 20)?;
                    let cid = integer(v, "customer_id")?;
                    let _ = catalog::get_customer_group(c, s.tenant(), company, group_id)
                        .await?
                        .ok_or(Error::NotFound)?;
                    json!({"company_id": company, "group_id": group_id, "customer_kind": ck, "customer_id": cid})
                }
                "price_tier.create" => {
                    let p = catalog::preview_create_price_tier(
                        c,
                        s,
                        company,
                        v,
                        &svc.records,
                        &svc.parties,
                        &svc.currencies,
                        &svc.products,
                        None,
                    )
                    .await?;
                    json!({"company_id": company, "target_kind": p.target_kind, "customer_kind": p.customer_kind, "customer_code": p.customer_code, "group_id": p.group_id, "product_id": p.product_id, "currency_code": p.currency_code, "min_quantity": p.min_quantity, "unit_price": p.unit_price, "valid_from": p.valid_from, "valid_to": p.valid_to})
                }
                "price_tier.update" => {
                    let (old, min_q, price, from, to, active) =
                        catalog::preview_update_price_tier(c, s, company, v, &svc.currencies, None)
                            .await?;
                    json!({"company_id": company, "before": old.json(), "min_quantity": min_q, "unit_price": price, "valid_from": from, "valid_to": to, "active": active})
                }
                "price_tier.set_active" => {
                    let active = v.get("active").and_then(Value::as_bool).ok_or_else(|| {
                        bilibi_agent_api::invalid("active", "Choose active or inactive.")
                    })?;
                    let mut patch = v.clone();
                    patch["active"] = json!(active);
                    let (old, _, _, _, _, active) = catalog::preview_update_price_tier(
                        c,
                        s,
                        company,
                        &patch,
                        &svc.currencies,
                        None,
                    )
                    .await?;
                    json!({"company_id": company, "id": old.id, "active": active})
                }
                _ => return Err(Error::NotFound),
            };
            Ok(out.into())
        })
    }
    fn commit<'a>(
        &'a self,
        tx: &'a mut MutationTransaction<'_>,
        s: &'a Scope,
        v: &'a Value,
    ) -> OperationFuture<'a> {
        Box::pin(async move {
            let company = integer(v, "company_id")?;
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
            let svc = services()?;
            let out = match self.0 {
                "incoterm.save" => {
                    let saved = catalog::commit_save_incoterm(tx, s, company, v).await?;
                    json!({"record": saved.json()})
                }
                "incoterm.set_active" => {
                    let code = required(v, "code", 32)?;
                    let active = v.get("active").and_then(Value::as_bool).ok_or_else(|| {
                        bilibi_agent_api::invalid("active", "Choose active or inactive.")
                    })?;
                    let rev = v.get("revision").and_then(Value::as_i64);
                    let saved =
                        catalog::commit_incoterm_active(tx, s, company, &code, active, rev).await?;
                    json!({"record": saved.json()})
                }
                "payment_term.create" => {
                    let saved = catalog::commit_create_payment_term(tx, s, company, v).await?;
                    json!({"id": saved.id, "record": saved.json()})
                }
                "payment_term.update" | "payment_term.set_active" => {
                    let saved = catalog::commit_update_payment_term(tx, s, company, v).await?;
                    json!({"id": saved.id, "record": saved.json()})
                }
                "customer_group.create" => {
                    let saved = catalog::commit_create_group(tx, s, company, v).await?;
                    json!({"id": saved.id, "record": saved.json()})
                }
                "customer_group.update" => {
                    let saved = catalog::commit_update_group(tx, s, company, v).await?;
                    json!({"id": saved.id, "record": saved.json()})
                }
                "customer_group.assign" => {
                    catalog::commit_assign_member(tx, s, company, v, &svc.records, &svc.parties)
                        .await?
                }
                "customer_group.remove_member" => {
                    catalog::commit_remove_member(tx, s, company, v).await?
                }
                "price_tier.create" => {
                    let saved = catalog::commit_create_price_tier(
                        tx,
                        s,
                        company,
                        v,
                        &svc.records,
                        &svc.parties,
                        &svc.currencies,
                        &svc.products,
                    )
                    .await?;
                    json!({"id": saved.id, "record": saved.json()})
                }
                "price_tier.update" | "price_tier.set_active" => {
                    let saved =
                        catalog::commit_update_price_tier(tx, s, company, v, &svc.currencies)
                            .await?;
                    json!({"id": saved.id, "record": saved.json()})
                }
                _ => return Err(Error::NotFound),
            };
            Ok(out.into())
        })
    }
}

fn schema(action: &str) -> Value {
    match action {
        "incoterm.list" | "payment_term.list" | "customer_group.list" => json!({
            "type": "object",
            "required": ["company_id"],
            "properties": {
                "company_id": {"type": "integer", "minimum": 1},
                "include_inactive": {"type": "boolean"}
            }
        }),
        "price_tier.list" => json!({
            "type": "object",
            "required": ["company_id"],
            "properties": {
                "company_id": {"type": "integer", "minimum": 1},
                "product_id": {"type": "integer", "minimum": 1},
                "currency_code": {"type": "string", "maxLength": 3},
                "include_inactive": {"type": "boolean"}
            }
        }),
        "incoterm.save" => json!({
            "type": "object",
            "required": ["company_id", "code", "description"],
            "properties": {
                "company_id": {"type": "integer", "minimum": 1},
                "code": {"type": "string", "maxLength": 32},
                "description": {"type": "string", "maxLength": 255},
                "active": {"type": "boolean"},
                "revision": {"type": "integer", "minimum": 0}
            }
        }),
        "incoterm.set_active" => json!({
            "type": "object",
            "required": ["company_id", "code", "active"],
            "properties": {
                "company_id": {"type": "integer", "minimum": 1},
                "code": {"type": "string", "maxLength": 32},
                "active": {"type": "boolean"},
                "revision": {"type": "integer", "minimum": 0}
            }
        }),
        "payment_term.create" => json!({
            "type": "object",
            "required": ["company_id", "code", "description", "rule_kind"],
            "properties": {
                "company_id": {"type": "integer", "minimum": 1},
                "code": {"type": "string", "maxLength": 50},
                "description": {"type": "string", "maxLength": 255},
                "rule_kind": {"type": "string", "enum": ["net_days", "against_document"]},
                "net_days": {"type": "integer", "minimum": 0, "maximum": 3650, "nullable": true}
            }
        }),
        "payment_term.update" => json!({
            "type": "object",
            "required": ["company_id", "id", "revision"],
            "properties": {
                "company_id": {"type": "integer", "minimum": 1},
                "id": {"type": "integer", "minimum": 1},
                "revision": {"type": "integer", "minimum": 1},
                "description": {"type": "string", "maxLength": 255},
                "rule_kind": {"type": "string", "enum": ["net_days", "against_document"]},
                "net_days": {"type": "integer", "minimum": 0, "maximum": 3650, "nullable": true},
                "active": {"type": "boolean"}
            }
        }),
        "payment_term.set_active" => json!({
            "type": "object",
            "required": ["company_id", "id", "revision", "active"],
            "properties": {
                "company_id": {"type": "integer", "minimum": 1},
                "id": {"type": "integer", "minimum": 1},
                "revision": {"type": "integer", "minimum": 1},
                "active": {"type": "boolean"}
            }
        }),
        "customer_group.create" => json!({
            "type": "object",
            "required": ["company_id", "code", "name"],
            "properties": {
                "company_id": {"type": "integer", "minimum": 1},
                "code": {"type": "string", "maxLength": 50},
                "name": {"type": "string", "maxLength": 160}
            }
        }),
        "customer_group.update" => json!({
            "type": "object",
            "required": ["company_id", "id", "revision"],
            "properties": {
                "company_id": {"type": "integer", "minimum": 1},
                "id": {"type": "integer", "minimum": 1},
                "revision": {"type": "integer", "minimum": 1},
                "name": {"type": "string", "maxLength": 160},
                "active": {"type": "boolean"}
            }
        }),
        "customer_group.assign" => json!({
            "type": "object",
            "required": ["company_id", "group_id", "customer_kind", "customer_code"],
            "properties": {
                "company_id": {"type": "integer", "minimum": 1},
                "group_id": {"type": "integer", "minimum": 1},
                "customer_kind": {"type": "string", "enum": ["company", "person"]},
                "customer_code": {"type": "string", "maxLength": 255}
            }
        }),
        "customer_group.remove_member" => json!({
            "type": "object",
            "required": ["company_id", "group_id", "customer_kind", "customer_id"],
            "properties": {
                "company_id": {"type": "integer", "minimum": 1},
                "group_id": {"type": "integer", "minimum": 1},
                "customer_kind": {"type": "string", "enum": ["company", "person"]},
                "customer_id": {"type": "integer", "minimum": 1}
            }
        }),
        "price_tier.create" => json!({
            "type": "object",
            "required": ["company_id", "target_kind", "product_id", "currency_code", "unit_price"],
            "properties": {
                "company_id": {"type": "integer", "minimum": 1},
                "target_kind": {"type": "string", "enum": ["customer", "group"]},
                "customer_kind": {"type": "string", "enum": ["company", "person"], "nullable": true},
                "customer_code": {"type": "string", "maxLength": 255, "nullable": true},
                "group_id": {"type": "integer", "minimum": 1, "nullable": true},
                "product_id": {"type": "integer", "minimum": 1},
                "currency_code": {"type": "string", "maxLength": 3},
                "min_quantity": {"type": "string", "maxLength": 30, "nullable": true},
                "unit_price": {"type": "string", "maxLength": 30},
                "valid_from": {"type": "string", "maxLength": 10, "nullable": true},
                "valid_to": {"type": "string", "maxLength": 10, "nullable": true}
            }
        }),
        "price_tier.update" => json!({
            "type": "object",
            "required": ["company_id", "id", "revision"],
            "properties": {
                "company_id": {"type": "integer", "minimum": 1},
                "id": {"type": "integer", "minimum": 1},
                "revision": {"type": "integer", "minimum": 1},
                "min_quantity": {"type": "string", "maxLength": 30, "nullable": true},
                "unit_price": {"type": "string", "maxLength": 30},
                "valid_from": {"type": "string", "maxLength": 10, "nullable": true},
                "valid_to": {"type": "string", "maxLength": 10, "nullable": true},
                "active": {"type": "boolean"}
            }
        }),
        _ => json!({
            "type": "object",
            "required": ["company_id", "id", "revision", "active"],
            "properties": {
                "company_id": {"type": "integer", "minimum": 1},
                "id": {"type": "integer", "minimum": 1},
                "revision": {"type": "integer", "minimum": 1},
                "active": {"type": "boolean"}
            }
        }),
    }
}

macro_rules! read_op {
    ($key:literal, $title:literal, $action:literal) => {
        Operation {
            key: $key,
            title: $title,
            summary: $title,
            keywords: &["sales", "commerce", "catalog", "incoterm", "payment", "price"],
            capability: VIEW,
            input: || schema($action),
            output: || json!({"type": "object"}),
            handler: Handler::Read(&CatalogRead($action)),
            channels: Channels::Every,
            step_up: &[],
        }
    };
}

macro_rules! write_op {
    ($key:literal, $title:literal, $action:literal) => {
        Operation {
            key: $key,
            title: $title,
            summary: $title,
            keywords: &["sales", "commerce", "catalog", "incoterm", "payment", "price"],
            capability: MANAGE,
            input: || schema($action),
            output: || json!({"type": "object"}),
            handler: Handler::SafeWrite(&CatalogWrite($action)),
            channels: Channels::Every,
            step_up: &[],
        }
    };
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "commerce/sales.catalog_operations",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Definitions {
            operations: &[
                read_op!("commerce.sales.incoterm.list", "List Incoterms", "incoterm.list"),
                write_op!("commerce.sales.incoterm.save", "Create or update an Incoterm", "incoterm.save"),
                write_op!("commerce.sales.incoterm.set_active", "Enable or disable an Incoterm", "incoterm.set_active"),
                read_op!("commerce.sales.payment_term.list", "List payment terms", "payment_term.list"),
                write_op!("commerce.sales.payment_term.create", "Create a payment term", "payment_term.create"),
                write_op!("commerce.sales.payment_term.update", "Update a payment term", "payment_term.update"),
                write_op!("commerce.sales.payment_term.set_active", "Enable or disable a payment term", "payment_term.set_active"),
                read_op!("commerce.sales.customer_group.list", "List customer price groups", "customer_group.list"),
                write_op!("commerce.sales.customer_group.create", "Create a customer price group", "customer_group.create"),
                write_op!("commerce.sales.customer_group.update", "Update a customer price group", "customer_group.update"),
                write_op!("commerce.sales.customer_group.assign", "Assign a customer to a price group", "customer_group.assign"),
                write_op!("commerce.sales.customer_group.remove_member", "Remove a customer from a price group", "customer_group.remove_member"),
                read_op!("commerce.sales.price_tier.list", "List customer price tiers", "price_tier.list"),
                write_op!("commerce.sales.price_tier.create", "Create a customer price tier", "price_tier.create"),
                write_op!("commerce.sales.price_tier.update", "Update a customer price tier", "price_tier.update"),
                write_op!("commerce.sales.price_tier.set_active", "Enable or disable a customer price tier", "price_tier.set_active"),
            ],
            guides: &[],
        },
    )
}
