//! Incoterms and payment terms company-maintained catalogs.
use super::normalize_code;
use crate::prepare::{integer, required, text};
use bilibi_agent_api::{Error, OperationClient, Result};
use bilibi_database::{Change, MutationTransaction};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

#[derive(Clone, Debug)]
pub(crate) struct Incoterm {
    pub id: Option<i64>,
    pub code: String,
    pub description: String,
    pub active: bool,
    pub revision: i64,
    pub standard: bool,
}
impl Incoterm {
    pub fn json(&self) -> Value {
        json!({
            "id": self.id,
            "code": self.code,
            "description": self.description,
            "active": self.active,
            "revision": self.revision,
            "standard": self.standard,
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct PaymentTerm {
    pub id: i64,
    pub code: String,
    pub description: String,
    pub rule_kind: String,
    pub net_days: Option<i32>,
    pub active: bool,
    pub revision: i64,
}
impl PaymentTerm {
    pub fn json(&self) -> Value {
        json!({
            "id": self.id,
            "code": self.code,
            "description": self.description,
            "rule_kind": self.rule_kind,
            "net_days": self.net_days,
            "active": self.active,
            "revision": self.revision,
        })
    }
    pub fn rule_label(&self) -> String {
        match (self.rule_kind.as_str(), self.net_days) {
            ("net_days", Some(0)) => "Due on receipt".into(),
            ("net_days", Some(days)) => format!("Net {days} days"),
            _ => "Against document".into(),
        }
    }
}

pub(crate) async fn list_incoterms(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    include_inactive: bool,
) -> bilibi_database::Result<Vec<Incoterm>> {
    let rows = c
        .query(
            "SELECT c.id, s.code, COALESCE(c.description, s.description) AS description, \
                    COALESCE(c.active, true) AS active, COALESCE(c.revision, 0) AS revision, \
                    true AS standard \
             FROM commerce_sales_standard_incoterms s \
             LEFT JOIN commerce_sales_incoterms c \
               ON c.tenant_id=$1 AND c.company_id=$2 AND c.code=s.code \
             UNION ALL \
             SELECT c.id, c.code, c.description, c.active, c.revision, false AS standard \
             FROM commerce_sales_incoterms c \
             WHERE c.tenant_id=$1 AND c.company_id=$2 \
               AND NOT EXISTS (SELECT 1 FROM commerce_sales_standard_incoterms s WHERE s.code=c.code) \
             ORDER BY code",
            &[&tenant, &company],
        )
        .await?;
    Ok(rows
        .into_iter()
        .filter_map(|r| {
            let active: bool = r.get(3);
            if !include_inactive && !active {
                return None;
            }
            Some(Incoterm {
                id: r.get(0),
                code: r.get(1),
                description: r.get(2),
                active,
                revision: r.get(4),
                standard: r.get(5),
            })
        })
        .collect())
}

pub(crate) async fn get_incoterm(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    code: &str,
) -> bilibi_database::Result<Option<Incoterm>> {
    let code = code.trim().to_ascii_uppercase();
    if code.is_empty() {
        return Ok(None);
    }
    let row = c
        .query_opt(
            "SELECT c.id, COALESCE(c.code, s.code) AS code, \
                    COALESCE(c.description, s.description) AS description, \
                    COALESCE(c.active, true) AS active, \
                    COALESCE(c.revision, 0) AS revision, \
                    (s.code IS NOT NULL) AS standard \
             FROM commerce_sales_standard_incoterms s \
             FULL OUTER JOIN ( \
                 SELECT id, code, description, active, revision \
                 FROM commerce_sales_incoterms \
                 WHERE tenant_id=$1 AND company_id=$2 \
             ) c ON c.code=s.code \
             WHERE COALESCE(c.code, s.code)=$3",
            &[&tenant, &company, &code],
        )
        .await?;
    Ok(row.map(|r| Incoterm {
        id: r.get(0),
        code: r.get(1),
        description: r.get(2),
        active: r.get(3),
        revision: r.get(4),
        standard: r.get(5),
    }))
}

pub(crate) async fn resolve_incoterm(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    raw: &str,
    held_code: Option<&str>,
) -> Result<Option<Incoterm>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let code = trimmed.to_ascii_uppercase();
    let term = get_incoterm(c, tenant, company, &code)
        .await?
        .ok_or_else(|| bilibi_agent_api::invalid("incoterm_code", "Choose a known Incoterm."))?;
    if !term.active && held_code != Some(term.code.as_str()) {
        return Err(bilibi_agent_api::invalid(
            "incoterm_code",
            "This Incoterm is inactive; choose an active one.",
        ));
    }
    Ok(Some(term))
}

pub(crate) async fn preview_save_incoterm(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    v: &Value,
) -> Result<(Incoterm, Option<Incoterm>)> {
    let code = normalize_code(text(v, "code"), "code", 32)?;
    let description = required(v, "description", 255)?;
    let existing = get_incoterm(c, scope.tenant(), company, &code).await?;
    let active = v
        .get("active")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| existing.as_ref().is_none_or(|t| t.active));
    if let Some(expected) = v.get("revision").and_then(Value::as_i64) {
        let current_rev = existing.as_ref().map_or(0, |t| t.revision);
        if expected != current_rev {
            return Err(bilibi_agent_api::record_changed(current_rev));
        }
    }
    let next = Incoterm {
        id: existing.as_ref().and_then(|t| t.id),
        code,
        description,
        active,
        revision: existing.as_ref().map_or(1, |t| t.revision + 1),
        standard: existing.as_ref().is_some_and(|t| t.standard),
    };
    Ok((next, existing))
}

pub(crate) async fn commit_save_incoterm(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    v: &Value,
) -> Result<Incoterm> {
    let (next, existing) = preview_save_incoterm(tx.sql(), scope, company, v).await?;
    let tenant = scope.tenant();
    let code = next.code.clone();
    let desc = next.description.clone();
    let active = next.active;
    let standard = next.standard;
    let before = existing.as_ref().map_or(json!({}), Incoterm::json);
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    "INSERT INTO commerce_sales_incoterms (tenant_id, company_id, code, description, active, revision) \
                     VALUES ($1, $2, $3, $4, $5, 1) \
                     ON CONFLICT (tenant_id, company_id, code) DO UPDATE \
                     SET description = EXCLUDED.description, active = EXCLUDED.active, revision = commerce_sales_incoterms.revision + 1 \
                     RETURNING id, code, description, active, revision",
                    &[&tenant, &company, &code, &desc, &active],
                )
                .await?;
            let saved = Incoterm {
                id: Some(row.get(0)),
                code: row.get(1),
                description: row.get(2),
                active: row.get(3),
                revision: row.get(4),
                standard,
            };
            let id = saved.id.unwrap_or_default();
            let change = Change {
                kind: "commerce.sales.incoterm".into(),
                id,
                old: before,
                new: saved.json(),
            };
            Ok((saved, vec![change]))
        })
    })
    .await
    .map_err(Into::into)
}

pub(crate) async fn commit_incoterm_active(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    code: &str,
    active: bool,
    expected_revision: Option<i64>,
) -> Result<Incoterm> {
    let existing = get_incoterm(tx.sql(), scope.tenant(), company, code)
        .await?
        .ok_or(Error::NotFound)?;
    if let Some(rev) = expected_revision {
        if rev != existing.revision {
            return Err(bilibi_agent_api::record_changed(existing.revision));
        }
    }
    let payload = json!({
        "code": existing.code,
        "description": existing.description,
        "active": active,
        "revision": existing.revision,
    });
    commit_save_incoterm(tx, scope, company, &payload).await
}

pub(crate) async fn list_payment_terms(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    include_inactive: bool,
) -> bilibi_database::Result<Vec<PaymentTerm>> {
    let rows = c
        .query(
            "SELECT id, code, description, rule_kind, net_days, active, revision \
             FROM commerce_sales_payment_terms \
             WHERE tenant_id=$1 AND company_id=$2 AND ($3 OR active) \
             ORDER BY code, id",
            &[&tenant, &company, &include_inactive],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| PaymentTerm {
            id: r.get(0),
            code: r.get(1),
            description: r.get(2),
            rule_kind: r.get(3),
            net_days: r.get(4),
            active: r.get(5),
            revision: r.get(6),
        })
        .collect())
}

pub(crate) async fn get_payment_term_by_code(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    code: &str,
) -> bilibi_database::Result<Option<PaymentTerm>> {
    let code = code.trim().to_ascii_uppercase();
    if code.is_empty() {
        return Ok(None);
    }
    let row = c
        .query_opt(
            "SELECT id, code, description, rule_kind, net_days, active, revision \
             FROM commerce_sales_payment_terms \
             WHERE tenant_id=$1 AND company_id=$2 AND code=$3",
            &[&tenant, &company, &code],
        )
        .await?;
    Ok(row.map(|r| PaymentTerm {
        id: r.get(0),
        code: r.get(1),
        description: r.get(2),
        rule_kind: r.get(3),
        net_days: r.get(4),
        active: r.get(5),
        revision: r.get(6),
    }))
}

pub(crate) async fn get_payment_term_by_id(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
) -> bilibi_database::Result<Option<PaymentTerm>> {
    let row = c
        .query_opt(
            "SELECT id, code, description, rule_kind, net_days, active, revision \
             FROM commerce_sales_payment_terms \
             WHERE tenant_id=$1 AND company_id=$2 AND id=$3",
            &[&tenant, &company, &id],
        )
        .await?;
    Ok(row.map(|r| PaymentTerm {
        id: r.get(0),
        code: r.get(1),
        description: r.get(2),
        rule_kind: r.get(3),
        net_days: r.get(4),
        active: r.get(5),
        revision: r.get(6),
    }))
}

pub(crate) async fn resolve_payment_term(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    raw: &str,
    held_code: Option<&str>,
) -> Result<Option<PaymentTerm>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let term = get_payment_term_by_code(c, tenant, company, trimmed)
        .await?
        .ok_or_else(|| {
            bilibi_agent_api::invalid("payment_term_code", "Choose a known payment term.")
        })?;
    if !term.active && held_code != Some(term.code.as_str()) {
        return Err(bilibi_agent_api::invalid(
            "payment_term_code",
            "This payment term is inactive; choose an active one.",
        ));
    }
    Ok(Some(term))
}

fn validate_payment_rule(v: &Value) -> Result<(String, Option<i32>)> {
    let rule_kind = required(v, "rule_kind", 30)?;
    match rule_kind.as_str() {
        "net_days" => {
            let days = v
                .get("net_days")
                .and_then(|val| {
                    val.as_i64()
                        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
                })
                .filter(|d| (0..=3650).contains(d))
                .ok_or_else(|| {
                    bilibi_agent_api::invalid("net_days", "Enter net days between 0 and 3,650.")
                })?;
            Ok((rule_kind, Some(days as i32)))
        }
        "against_document" => {
            if v.get("net_days").is_some_and(|val| {
                !val.is_null() && !val.as_str().is_some_and(|s| s.trim().is_empty())
            }) {
                return Err(bilibi_agent_api::invalid(
                    "net_days",
                    "Clear net days for an against-document payment term.",
                ));
            }
            Ok((rule_kind, None))
        }
        _ => Err(bilibi_agent_api::invalid(
            "rule_kind",
            "Choose Net days or Against document.",
        )),
    }
}

pub(crate) async fn preview_create_payment_term(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    v: &Value,
) -> Result<(String, String, String, Option<i32>)> {
    let code = normalize_code(text(v, "code"), "code", 50)?;
    let description = required(v, "description", 255)?;
    let (rule_kind, net_days) = validate_payment_rule(v)?;
    if get_payment_term_by_code(c, scope.tenant(), company, &code)
        .await?
        .is_some()
    {
        return Err(bilibi_agent_api::invalid(
            "code",
            "This payment term code already exists.",
        ));
    }
    Ok((code, description, rule_kind, net_days))
}

pub(crate) async fn commit_create_payment_term(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    v: &Value,
) -> Result<PaymentTerm> {
    let (code, description, rule_kind, net_days) =
        preview_create_payment_term(tx.sql(), scope, company, v).await?;
    let tenant = scope.tenant();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    "INSERT INTO commerce_sales_payment_terms (tenant_id, company_id, code, description, rule_kind, net_days) \
                     VALUES ($1, $2, $3, $4, $5, $6) \
                     RETURNING id, code, description, rule_kind, net_days, active, revision",
                    &[&tenant, &company, &code, &description, &rule_kind, &net_days],
                )
                .await?;
            let saved = PaymentTerm {
                id: row.get(0),
                code: row.get(1),
                description: row.get(2),
                rule_kind: row.get(3),
                net_days: row.get(4),
                active: row.get(5),
                revision: row.get(6),
            };
            let change = Change {
                kind: "commerce.sales.payment_term".into(),
                id: saved.id,
                old: json!({}),
                new: saved.json(),
            };
            Ok((saved, vec![change]))
        })
    })
    .await
    .map_err(Into::into)
}

pub(crate) async fn preview_update_payment_term(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    v: &Value,
) -> Result<(PaymentTerm, String, String, Option<i32>, bool)> {
    let id = integer(v, "id")?;
    let revision = integer(v, "revision")?;
    let old = get_payment_term_by_id(c, scope.tenant(), company, id)
        .await?
        .ok_or(Error::NotFound)?;
    if revision != old.revision {
        return Err(bilibi_agent_api::record_changed(old.revision));
    }
    let description = if v.get("description").is_some() {
        required(v, "description", 255)?
    } else {
        old.description.clone()
    };
    let (rule_kind, net_days) = if v.get("rule_kind").is_some() || v.get("net_days").is_some() {
        let rule_kind_val = v
            .get("rule_kind")
            .cloned()
            .unwrap_or_else(|| json!(old.rule_kind));
        let mut merged = json!({ "rule_kind": rule_kind_val });
        if let Some(nd) = v.get("net_days") {
            merged["net_days"] = nd.clone();
        } else if rule_kind_val.as_str() == Some(old.rule_kind.as_str()) {
            merged["net_days"] = json!(old.net_days);
        }
        validate_payment_rule(&merged)?
    } else {
        (old.rule_kind.clone(), old.net_days)
    };
    let active = v
        .get("active")
        .and_then(Value::as_bool)
        .unwrap_or(old.active);
    Ok((old, description, rule_kind, net_days, active))
}

pub(crate) async fn commit_update_payment_term(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    v: &Value,
) -> Result<PaymentTerm> {
    let (old, description, rule_kind, net_days, active) =
        preview_update_payment_term(tx.sql(), scope, company, v).await?;
    let tenant = scope.tenant();
    let id = old.id;
    let before = old.json();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    "UPDATE commerce_sales_payment_terms \
                     SET description=$4, rule_kind=$5, net_days=$6, active=$7, revision=revision+1 \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3 \
                     RETURNING id, code, description, rule_kind, net_days, active, revision",
                    &[
                        &tenant,
                        &company,
                        &id,
                        &description,
                        &rule_kind,
                        &net_days,
                        &active,
                    ],
                )
                .await?;
            let saved = PaymentTerm {
                id: row.get(0),
                code: row.get(1),
                description: row.get(2),
                rule_kind: row.get(3),
                net_days: row.get(4),
                active: row.get(5),
                revision: row.get(6),
            };
            let change = Change {
                kind: "commerce.sales.payment_term".into(),
                id: saved.id,
                old: before,
                new: saved.json(),
            };
            Ok((saved, vec![change]))
        })
    })
    .await
    .map_err(Into::into)
}
