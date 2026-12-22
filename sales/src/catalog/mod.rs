//! Company-maintained catalogs: Incoterms, payment terms, customer price groups,
//! and customer/group price tiers.
mod groups;
mod pricing;
mod terms;

use bilibi_agent_api::Result;
use jiff::civil::Date;
use serde_json::Value;
use std::str::FromStr;

pub(crate) use groups::{
    affiliated_person_ids, apply_contact, commit_assign_member, commit_create_group,
    commit_remove_member, commit_update_group, get_customer_group, list_customer_groups,
    list_group_members, preview_assign_member, preview_create_group, preview_update_group,
    verify_contact, verify_customer, CustomerGroup, GroupMember, VerifiedCustomer,
};
pub(crate) use pricing::{
    commit_create_price_tier, commit_update_price_tier, get_price_tier, list_price_tiers,
    preview_create_price_tier, preview_update_price_tier, resolve_unit_price, PriceTier,
};
pub(crate) use terms::{
    commit_create_payment_term, commit_incoterm_active, commit_save_incoterm,
    commit_update_payment_term, get_incoterm, get_payment_term_by_code, get_payment_term_by_id,
    list_incoterms, list_payment_terms, preview_create_payment_term, preview_save_incoterm,
    preview_update_payment_term, resolve_incoterm, resolve_payment_term, Incoterm, PaymentTerm,
};

pub(super) fn normalize_code(raw: &str, field: &str, max: usize) -> Result<String> {
    let code = raw.trim().to_ascii_uppercase();
    if code.is_empty() || code.len() > max {
        return Err(bilibi_agent_api::invalid(
            field,
            format!("Enter a code (1 to {max} characters)."),
        ));
    }
    if !code
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(bilibi_agent_api::invalid(
            field,
            "Use letters, numbers, '-', '_' or '.' in the code.",
        ));
    }
    Ok(code)
}

pub(super) fn optional_date(v: &Value, key: &str) -> Result<Option<String>> {
    let Some(raw) = v.get(key) else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let s = raw.as_str().unwrap_or_default().trim();
    if s.is_empty() {
        return Ok(None);
    }
    if s.len() != 10 || Date::from_str(s).is_err() {
        return Err(bilibi_agent_api::invalid(
            key,
            "Enter a date as YYYY-MM-DD.",
        ));
    }
    Ok(Some(s.to_owned()))
}

pub(crate) async fn apply_terms(
    c: &dyn bilibi_agent_api::OperationClient,
    tenant: i64,
    co: i64,
    v: &Value,
    facts: &mut Value,
    held_incoterm: Option<&str>,
    held_payment: Option<&str>,
) -> Result<()> {
    if let Some(raw) = v.get("incoterm_code") {
        let code = if raw.is_null() {
            ""
        } else {
            raw.as_str().unwrap_or_default().trim()
        };
        if let Some(term) = resolve_incoterm(c, tenant, co, code, held_incoterm).await? {
            facts["incoterm_code"] = serde_json::json!(term.code);
            facts["incoterm_description"] = serde_json::json!(term.description);
        } else {
            facts["incoterm_code"] = Value::Null;
            facts["incoterm_description"] = Value::Null;
        }
    }
    if let Some(raw) = v.get("payment_term_code") {
        let code = if raw.is_null() {
            ""
        } else {
            raw.as_str().unwrap_or_default().trim()
        };
        if let Some(term) = resolve_payment_term(c, tenant, co, code, held_payment).await? {
            facts["payment_term_code"] = serde_json::json!(term.code);
            facts["payment_term_description"] = serde_json::json!(term.description);
            facts["payment_term_rule_kind"] = serde_json::json!(term.rule_kind);
            facts["payment_term_net_days"] = serde_json::json!(term.net_days);
        } else {
            facts["payment_term_code"] = Value::Null;
            facts["payment_term_description"] = Value::Null;
            facts["payment_term_rule_kind"] = Value::Null;
            facts["payment_term_net_days"] = Value::Null;
        }
    }
    Ok(())
}
