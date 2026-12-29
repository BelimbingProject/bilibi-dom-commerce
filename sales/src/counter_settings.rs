//! Company counter defaults: walk-in customer, tax-inclusive shelf pricing
//! and default counter tax code.
use crate::{
    catalog::{self, VerifiedCustomer},
    operations::services,
    prepare::{integer, required},
    tax, MANAGE, MODULE, SETTINGS_MANAGE, VIEW,
};
use bilibi_agent_api::{
    Channels, Definitions, Error, Handler, Operation, OperationClient, OperationFuture,
    ReadHandler, Result, WriteHandler, DEFINITIONS,
};
use bilibi_database::{Change, MutationTransaction};
use bilibi_module_registry::{Contribution, Provenance};
use bilibi_party_ids::{OrganisationId, PartyId, PersonId};
use bilibi_person::{Custom as PersonCustom, PersonInput, PersonKind};
use bilibi_settings::{
    Definition, Editor, ScopeKind, Setting, Target, ValueType, DEFINITIONS as SETTINGS,
};
use bilibi_tenancy::Scope;
use serde_json::{json, Value};

pub(crate) const PRICES_INCLUDE_TAX_SETTING: &str = "commerce.sales.prices_include_tax";
pub(crate) const DEFAULT_TAX_CODE_SETTING: &str = "commerce.sales.default_tax_code";
pub(crate) const DEFAULT_WALK_IN_CODE: &str = "walk_in";
pub(crate) const DEFAULT_WALK_IN_NAME: &str = "Walk-in customer";

const WALK_IN_UNAVAILABLE_MSG: &str =
    "Choose a customer on this sale, or set an active walk-in customer for this company.";

pub(crate) const CONFIG_GET_OP: &str = "commerce.sales.counter_config.get";
pub(crate) const CONFIG_SAVE_OP: &str = "commerce.sales.counter_config.save";

fn default_false() -> Value {
    Value::Bool(false)
}
fn default_empty() -> Value {
    Value::String(String::new())
}

static PRICES_INCLUDE_TAX: Setting = Definition {
    value_type: ValueType::Boolean,
    scopes: &[ScopeKind::Company],
    default: default_false,
    nullable: false,
    encrypted: false,
    minimum: None,
    maximum: None,
    validator: None,
    editor: Some(Editor {
        group: "Commerce",
        label: "Counter shelf prices include tax",
        help: "Treat unit prices on counter sales as tax-inclusive.",
        capability: Some(SETTINGS_MANAGE),
        reveal_duration_ms: 5_000,
    }),
}
.manage_capability(SETTINGS_MANAGE);

static DEFAULT_TAX_CODE: Setting = Definition {
    value_type: ValueType::String,
    scopes: &[ScopeKind::Company],
    default: default_empty,
    nullable: false,
    encrypted: false,
    minimum: None,
    maximum: None,
    validator: None,
    editor: Some(Editor {
        group: "Commerce",
        label: "Default tax code",
        help: "Use on quotations, orders and counter sales when the product has no tax code.",
        capability: Some(SETTINGS_MANAGE),
        reveal_duration_ms: 5_000,
    }),
}
.manage_capability(SETTINGS_MANAGE);

inventory::submit! {
    Contribution::new(
        SETTINGS,
        PRICES_INCLUDE_TAX_SETTING,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &PRICES_INCLUDE_TAX,
    )
}
inventory::submit! {
    Contribution::new(
        SETTINGS,
        DEFAULT_TAX_CODE_SETTING,
        Provenance { module: MODULE, source: file!(), line: line!() },
        &DEFAULT_TAX_CODE,
    )
}

pub(crate) async fn prices_include_tax(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
) -> Result<bool> {
    let id = OrganisationId::new(company).map_err(|_| Error::NotFound)?;
    let resolved = services()?
        .settings
        .get(c, scope, Target::Company(id), PRICES_INCLUDE_TAX_SETTING)
        .await?;
    Ok(resolved.value.as_bool().unwrap_or(false))
}

pub(crate) async fn default_tax_code(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
) -> Result<Option<String>> {
    let id = OrganisationId::new(company).map_err(|_| Error::NotFound)?;
    let resolved = services()?
        .settings
        .get(c, scope, Target::Company(id), DEFAULT_TAX_CODE_SETTING)
        .await?;
    Ok(tax::code_key(resolved.value.as_str()))
}

async fn configured_walk_in(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
) -> Result<Option<VerifiedCustomer>> {
    let row = c
        .query_opt(
            "SELECT walk_in_customer_kind, walk_in_customer_id \
             FROM commerce_sales_counter_configs \
             WHERE tenant_id=$1 AND company_id=$2",
            &[&scope.tenant(), &company],
        )
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let kind: String = row.get(0);
    let id: i64 = row.get(1);
    let party = match kind.as_str() {
        "company" => OrganisationId::new(id).ok().map(PartyId::Organisation),
        "person" => PersonId::new(id).ok().map(PartyId::Person),
        _ => None,
    };
    let Some(party) = party else {
        return Ok(None);
    };
    let svc = services()?;
    let Ok(identity) = svc.parties.party_identity(c, scope, party).await else {
        return Ok(None);
    };
    if identity.status != "active" || (kind == "company" && identity.record_id() == company) {
        return Ok(None);
    }
    if svc
        .records
        .check(c, scope, &kind, &id.to_string())
        .await?
        .is_err()
    {
        return Ok(None);
    }
    Ok(Some(VerifiedCustomer {
        kind,
        id: identity.record_id(),
        code: identity.code,
        name: identity.name,
    }))
}

async fn existing_default_walk_in(
    c: &dyn OperationClient,
    scope: &Scope,
) -> Result<Option<VerifiedCustomer>> {
    let svc = services()?;
    let found = svc
        .parties
        .parties_by_codes(c, scope, &[DEFAULT_WALK_IN_CODE.to_owned()])
        .await?
        .into_iter()
        .find(|p| p.record_kind() == "person" && p.status == "active");
    let Some(identity) = found else {
        return Ok(None);
    };
    if svc
        .records
        .check(c, scope, "person", &identity.record_id().to_string())
        .await?
        .is_err()
    {
        return Ok(None);
    }
    Ok(Some(VerifiedCustomer {
        kind: "person".into(),
        id: identity.record_id(),
        code: identity.code,
        name: identity.name,
    }))
}

async fn has_walk_in_config_row(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
) -> bilibi_database::Result<bool> {
    Ok(c.query_opt(
        "SELECT revision FROM commerce_sales_counter_configs \
         WHERE tenant_id=$1 AND company_id=$2",
        &[&tenant, &company],
    )
    .await?
    .is_some())
}

async fn default_walk_in_code_taken(c: &dyn OperationClient, scope: &Scope) -> Result<bool> {
    Ok(!services()?
        .parties
        .parties_by_codes(c, scope, &[DEFAULT_WALK_IN_CODE.to_owned()])
        .await?
        .is_empty())
}

enum WalkIn {
    Configured(VerifiedCustomer),
    Unrecorded(VerifiedCustomer),
    Unavailable,
    Missing,
}

async fn find_walk_in(c: &dyn OperationClient, scope: &Scope, company: i64) -> Result<WalkIn> {
    if has_walk_in_config_row(c, scope.tenant(), company).await? {
        return Ok(configured_walk_in(c, scope, company)
            .await?
            .map_or(WalkIn::Unavailable, WalkIn::Configured));
    }
    if let Some(existing) = existing_default_walk_in(c, scope).await? {
        return Ok(WalkIn::Unrecorded(existing));
    }
    Ok(if default_walk_in_code_taken(c, scope).await? {
        WalkIn::Unavailable
    } else {
        WalkIn::Missing
    })
}

/// The existing customer a counter sale without a chosen customer is sold to.
pub(crate) async fn effective_walk_in(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
) -> Result<Option<VerifiedCustomer>> {
    Ok(match find_walk_in(c, scope, company).await? {
        WalkIn::Configured(customer) | WalkIn::Unrecorded(customer) => Some(customer),
        WalkIn::Unavailable | WalkIn::Missing => None,
    })
}

/// Both the picker and the prepared order supply the party's canonical code.
pub(crate) async fn can_sell_on_account(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    kind: &str,
    code: &str,
) -> Result<bool> {
    if kind.is_empty() || code.is_empty() {
        return Ok(false);
    }
    Ok(effective_walk_in(c, scope, company)
        .await?
        .is_none_or(|walk_in| walk_in.kind != kind || walk_in.code != code))
}

fn walk_in_unavailable() -> Error {
    bilibi_agent_api::invalid("customer_code", WALK_IN_UNAVAILABLE_MSG)
}

async fn persist_walk_in_config(
    tx: &mut MutationTransaction<'_>,
    tenant: i64,
    company: i64,
    kind: &str,
    customer_id: i64,
) -> bilibi_database::Result<()> {
    let kind_owned = kind.to_owned();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let old = sql
                .query_opt(
                    "SELECT walk_in_customer_kind, walk_in_customer_id, revision \
                     FROM commerce_sales_counter_configs \
                     WHERE tenant_id=$1 AND company_id=$2",
                    &[&tenant, &company],
                )
                .await?
                .map(|r| {
                    json!({
                        "company_id": company,
                        "walk_in_customer_kind": r.get::<_, String>(0),
                        "walk_in_customer_id": r.get::<_, i64>(1),
                        "revision": r.get::<_, i64>(2),
                    })
                })
                .unwrap_or_else(|| json!({}));
            let row = sql
                .query_one(
                    "INSERT INTO commerce_sales_counter_configs \
                     (tenant_id, company_id, walk_in_customer_kind, walk_in_customer_id) \
                     VALUES ($1, $2, $3, $4) \
                     ON CONFLICT (tenant_id, company_id) DO UPDATE \
                     SET walk_in_customer_kind = EXCLUDED.walk_in_customer_kind, \
                         walk_in_customer_id = EXCLUDED.walk_in_customer_id, \
                         revision = commerce_sales_counter_configs.revision + 1 \
                     RETURNING revision",
                    &[&tenant, &company, &kind_owned, &customer_id],
                )
                .await?;
            let revision: i64 = row.get(0);
            let change = Change {
                kind: "commerce.sales.counter_config".into(),
                id: company,
                old,
                new: json!({
                    "company_id": company,
                    "walk_in_customer_kind": kind_owned,
                    "walk_in_customer_id": customer_id,
                    "revision": revision,
                }),
            };
            Ok(((), vec![change]))
        })
    })
    .await
}

/// Resolve an existing walk-in customer during preview, or verify the caller
/// can create the default Walk-in customer contact on commit.
pub(crate) async fn preview_walk_in(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
) -> Result<(Option<VerifiedCustomer>, String)> {
    match find_walk_in(c, scope, company).await? {
        WalkIn::Configured(customer) | WalkIn::Unrecorded(customer) => {
            let code = customer.code.clone();
            return Ok((Some(customer), code));
        }
        WalkIn::Unavailable => return Err(walk_in_unavailable()),
        WalkIn::Missing => {}
    }
    let input = PersonInput {
        name: DEFAULT_WALK_IN_NAME.into(),
        kind: PersonKind::Human,
        email: None,
        phone: None,
    };
    bilibi_person::preview_person(c, scope, &input)
        .await
        .map_err(map_person_error)?;
    Ok((None, DEFAULT_WALK_IN_CODE.to_owned()))
}

/// Resolve a walk-in `VerifiedCustomer` during `prepare::prepare` preview
/// (using `id: 0` when the default walk-in person will be created on commit).
pub(crate) async fn resolve_walk_in_for_prepare(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
) -> Result<VerifiedCustomer> {
    let (existing, proposed_code) = preview_walk_in(c, scope, company).await?;
    Ok(existing.unwrap_or_else(|| VerifiedCustomer {
        kind: "person".into(),
        id: 0,
        code: proposed_code,
        name: DEFAULT_WALK_IN_NAME.into(),
    }))
}

pub(crate) fn check_expected_walk_in(expected: &Value, actual: Option<(&str, i64)>) -> Result<()> {
    let matches = match actual {
        Some((kind, id)) => {
            expected["kind"].as_str() == Some(kind) && expected["id"].as_i64() == Some(id)
        }
        None => expected.is_null(),
    };
    if !matches {
        return Err(bilibi_agent_api::invalid(
            "expected_walk_in",
            "Check the updated walk-in customer before paying.",
        ));
    }
    Ok(())
}

/// Resolve the company's walk-in customer on commit, auto-provisioning the
/// default Core Person (`Walk-in customer`) on first counter sale if needed.
pub(crate) async fn resolve_or_create_walk_in(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    expected: Option<&Value>,
) -> Result<VerifiedCustomer> {
    // Match configuration saves: lock the company before the walk-in configuration.
    check_company_writable(tx.sql(), scope, company, true).await?;
    let walk_in = find_walk_in(tx.sql(), scope, company).await?;
    if let Some(expected) = expected {
        let actual = match &walk_in {
            WalkIn::Configured(customer) | WalkIn::Unrecorded(customer) => {
                Some((customer.kind.as_str(), customer.id))
            }
            WalkIn::Missing => None,
            WalkIn::Unavailable => return Err(walk_in_unavailable()),
        };
        check_expected_walk_in(expected, actual)?;
    }
    match walk_in {
        WalkIn::Configured(customer) => return Ok(customer),
        WalkIn::Unrecorded(existing) => {
            persist_walk_in_config(tx, scope.tenant(), company, &existing.kind, existing.id)
                .await?;
            return Ok(existing);
        }
        WalkIn::Unavailable => return Err(walk_in_unavailable()),
        WalkIn::Missing => {}
    }
    let input = PersonInput {
        name: DEFAULT_WALK_IN_NAME.into(),
        kind: PersonKind::Human,
        email: None,
        phone: None,
    };
    let created = bilibi_person::create_person_with_code(
        tx,
        scope,
        &input,
        Some(DEFAULT_WALK_IN_CODE),
        &PersonCustom::new(),
    )
    .await
    .map_err(map_person_error)?;
    let customer = VerifiedCustomer {
        kind: "person".into(),
        id: created.id.get(),
        code: created.code,
        name: created.name,
    };
    persist_walk_in_config(tx, scope.tenant(), company, &customer.kind, customer.id).await?;
    Ok(customer)
}

fn map_person_error(err: bilibi_person::WriteError) -> Error {
    match err {
        bilibi_person::WriteError::Backend(bilibi_database::Error::Forbidden) => {
            walk_in_unavailable()
        }
        bilibi_person::WriteError::Backend(other) => other.into(),
        _ => walk_in_unavailable(),
    }
}

pub(crate) async fn check_company_writable(
    c: &dyn OperationClient,
    s: &Scope,
    company: i64,
    lock: bool,
) -> Result<()> {
    if !lock {
        bilibi_company::preview_writable_company(c, company, "company_id")?;
    }
    bilibi_company::require_writable(c, s, company, lock)
        .await
        .map(|_| ())
        .map_err(|e| match e {
            bilibi_company::WriteError::Archived => bilibi_agent_api::invalid(
                "company_id",
                "This company is archived; nothing in it can change.",
            ),
            bilibi_company::WriteError::NotFound => Error::NotFound,
            bilibi_company::WriteError::Access(error) => error.into(),
            _ => bilibi_database::Error::Internal.into(),
        })
}

struct CounterConfigGet;
impl ReadHandler for CounterConfigGet {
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
            let walk_in = configured_walk_in(c, s, company).await?;
            let incl = prices_include_tax(c, s, company).await?;
            let def_tax = default_tax_code(c, s, company).await?;
            Ok(json!({
                "company_id": company,
                "prices_include_tax": incl,
                "default_tax_code": def_tax,
                "walk_in_customer": walk_in.map(|w| json!({
                    "kind": w.kind,
                    "id": w.id,
                    "code": w.code,
                    "name": w.name,
                })),
            })
            .into())
        })
    }
}

struct CounterConfigSave;
impl WriteHandler for CounterConfigSave {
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
            crate::authorize(c, s, company, MANAGE).await?;
            check_company_writable(c, s, company, false).await?;
            let svc = services()?;
            let kind = required(v, "walk_in_customer_kind", 20)?;
            let code = required(v, "walk_in_customer_code", 255)?;
            let customer =
                catalog::verify_customer(c, s, company, &svc.records, &svc.parties, &kind, &code)
                    .await?;
            Ok(json!({
                "company_id": company,
                "walk_in_customer": {
                    "kind": customer.kind,
                    "id": customer.id,
                    "code": customer.code,
                    "name": customer.name,
                }
            })
            .into())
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
            check_company_writable(tx.sql(), s, company, true).await?;
            let svc = services()?;
            let kind = required(v, "walk_in_customer_kind", 20)?;
            let code = required(v, "walk_in_customer_code", 255)?;
            let customer = catalog::verify_customer(
                tx.sql(),
                s,
                company,
                &svc.records,
                &svc.parties,
                &kind,
                &code,
            )
            .await?;
            persist_walk_in_config(tx, s.tenant(), company, &customer.kind, customer.id).await?;
            Ok(json!({
                "company_id": company,
                "walk_in_customer": {
                    "kind": customer.kind,
                    "id": customer.id,
                    "code": customer.code,
                    "name": customer.name,
                }
            })
            .into())
        })
    }
}

inventory::submit! {
    Contribution::new(
        DEFINITIONS,
        "commerce/sales.counter_settings",
        Provenance { module: MODULE, source: file!(), line: line!() },
        &Definitions {
            operations: &[
                Operation {
                    key: CONFIG_GET_OP,
                    title: "Read company counter settings",
                    summary: "Read the walk-in customer, tax-inclusive shelf price switch and default counter tax code for a selling company.",
                    keywords: &["commerce", "sales", "counter", "walk-in", "tax", "retail"],
                    capability: VIEW,
                    input: || json!({
                        "type": "object",
                        "required": ["company_id"],
                        "properties": { "company_id": { "type": "integer", "minimum": 1 } }
                    }),
                    output: || json!({ "type": "object" }),
                    handler: Handler::Read(&CounterConfigGet),
                    channels: Channels::Every,
                    step_up: &[],
                },
                Operation {
                    key: CONFIG_SAVE_OP,
                    title: "Set company walk-in customer",
                    summary: "Choose the default Core company or person used when a counter sale omits customer_code.",
                    keywords: &["commerce", "sales", "counter", "walk-in", "customer", "retail"],
                    capability: MANAGE,
                    input: || json!({
                        "type": "object",
                        "required": ["company_id", "walk_in_customer_kind", "walk_in_customer_code"],
                        "properties": {
                            "company_id": { "type": "integer", "minimum": 1 },
                            "walk_in_customer_kind": { "type": "string", "enum": ["company", "person"] },
                            "walk_in_customer_code": { "type": "string", "maxLength": 255 }
                        }
                    }),
                    output: || json!({ "type": "object" }),
                    handler: Handler::SafeWrite(&CounterConfigSave),
                    channels: Channels::Every,
                    step_up: &[],
                },
            ],
            guides: &[],
        },
    )
}
