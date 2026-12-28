//! Company policy applies to sellers only. A seller needs both posting
//! permissions, while supervisor authority remains a separate pair of grants.
use crate::{
    operations::services, CONFIRM, COUNTER_REVERSE, MANAGE, MODULE, RETURNS_MANAGE, SETTINGS_MANAGE,
};
use bilibi_agent_api::{Error, OperationClient, Result};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_party_ids::OrganisationId;
use bilibi_settings::{
    Definition, Editor, ScopeKind, Setting, Target, Validator, ValueType, DEFINITIONS,
};
use bilibi_settings_editor::{ChoiceControl, ChoiceSetting, ChoiceSource, CHOICE_SETTINGS};
use bilibi_tenancy::Scope;
use serde_json::json;

const POLICY: &str = "commerce.sales.counter_undo_policy";
const MINUTES: &str = "commerce.sales.counter_undo_minutes";
const CHOICES: &[(&str, &str)] = &[
    ("Own sales within the time limit (recommended)", "own"),
    ("Any seller, any sale", "any"),
    ("Sales supervisors only", "supervisors"),
];

static WHO: Setting = Definition {
    value_type: ValueType::String,
    scopes: &[ScopeKind::Company],
    default: || json!("own"),
    nullable: false,
    encrypted: false,
    minimum: None,
    maximum: None,
    validator: Some(Validator {
        accepts: |v| CHOICES.iter().any(|(_, code)| v.as_str() == Some(*code)),
        message: "Choose who can undo a counter sale.",
    }),
    editor: Some(Editor {
        group: "Commerce",
        label: "Who can undo a counter sale",
        help: "Sellers must give a reason. Sales supervisors can always undo a sale.",
        capability: Some(SETTINGS_MANAGE),
        reveal_duration_ms: 5_000,
    }),
}
.manage_capability(SETTINGS_MANAGE);

static WINDOW: Setting = Definition {
    value_type: ValueType::Integer,
    scopes: &[ScopeKind::Company],
    default: || json!(5),
    nullable: false,
    encrypted: false,
    minimum: Some(1.0),
    maximum: None,
    validator: None,
    editor: Some(Editor {
        group: "Commerce",
        label: "Counter sale undo time limit (minutes)",
        help: "Applies only when sellers can undo their own sales within a time limit.",
        capability: Some(SETTINGS_MANAGE),
        reveal_duration_ms: 5_000,
    }),
}
.manage_capability(SETTINGS_MANAGE);

inventory::submit! { Contribution::new(DEFINITIONS, POLICY, Provenance { module: MODULE, source: file!(), line: line!() }, &WHO) }
inventory::submit! { Contribution::new(DEFINITIONS, MINUTES, Provenance { module: MODULE, source: file!(), line: line!() }, &WINDOW) }
inventory::submit! { Contribution::new(CHOICE_SETTINGS, POLICY, Provenance { module: MODULE, source: file!(), line: line!() }, &ChoiceSetting {
    control: ChoiceControl::Select(ChoiceSource::Fixed(CHOICES)),
}) }

#[derive(Clone, Copy)]
pub(super) enum Authority {
    Supervisor,
    Seller,
}

pub(super) async fn authorize(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    check: super::Check,
) -> Result<Authority> {
    let grants =
        bilibi_authz::effective_grants_in_company(c.sql_client().await?, s, Some(company)).await?;
    let holds = |key: &str| grants.allowed.contains(key);
    let (authority, keys) = if holds(COUNTER_REVERSE) && holds(RETURNS_MANAGE) {
        (Authority::Supervisor, [COUNTER_REVERSE, RETURNS_MANAGE])
    } else if holds(MANAGE)
        && holds(CONFIRM)
        && !grants.direct_denied.contains(COUNTER_REVERSE)
        && !grants.direct_denied.contains(RETURNS_MANAGE)
    {
        (Authority::Seller, [MANAGE, CONFIRM])
    } else {
        return Err(Error::Forbidden);
    };
    // The page already proved the workplace for view. Avoid recording
    // authority decisions for every refresh of the same order.
    if check != super::Check::Page {
        for key in keys {
            crate::authorize(c, s, company, key).await?;
        }
    }
    Ok(authority)
}

pub(super) async fn check_seller(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    order: i64,
) -> Result<()> {
    let settings = &services()?.settings;
    let target = Target::Company(OrganisationId::new(company).map_err(|_| Error::NotFound)?);
    match settings.get(c, s, target, POLICY).await?.value.as_str() {
        Some("any") => return Ok(()),
        Some("own") => (),
        _ => {
            return Err(bilibi_agent_api::invalid(
                "id",
                "Ask a Sales supervisor to undo this sale.",
            ))
        }
    }
    let minutes = settings
        .get(c, s, target, MINUTES)
        .await?
        .value
        .as_i64()
        .ok_or(bilibi_database::Error::Internal)?;
    // The posting transition records Scope::user() for browser and agent alike.
    // Ignore later shipping edits and use wall time after any lock wait.
    let posting = c.query_opt(
        "SELECT user_id, EXTRACT(EPOCH FROM ((clock_timestamp() AT TIME ZONE 'UTC') - recorded_at))
            BETWEEN 0 AND $4::bigint::numeric * 60
         FROM commerce_sales_history
         WHERE tenant_id=$1 AND company_id=$2 AND document_id=$3
           AND to_status='confirmed' AND from_status IS DISTINCT FROM 'confirmed'
         ORDER BY id LIMIT 1",
        &[&s.tenant(), &company, &order, &minutes],
    ).await?;
    let Some(row) = posting.filter(|row| row.get::<_, i64>(0) == s.user()) else {
        return Err(bilibi_agent_api::invalid(
            "id",
            "Ask the seller who posted this sale or a Sales supervisor to undo it.",
        ));
    };
    if !row.get::<_, bool>(1) {
        return Err(bilibi_agent_api::invalid(
            "id",
            "The time limit has passed. Ask a Sales supervisor to undo this sale.",
        ));
    }
    Ok(())
}
