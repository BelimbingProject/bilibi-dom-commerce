//! Customer price groups and group membership.
use super::normalize_code;
use crate::prepare::{integer, required, text};
use bilibi_agent_api::{Error, OperationClient, Result};
use bilibi_database::{Change, MutationTransaction};
use bilibi_party_ids::{PartyId, PersonId};
use bilibi_records::Records;
use bilibi_tenancy::{PartyProofs, Scope};
use serde_json::{json, Value};

#[derive(Clone, Debug)]
pub(crate) struct CustomerGroup {
    pub id: i64,
    pub code: String,
    pub name: String,
    pub active: bool,
    pub revision: i64,
    pub member_count: i64,
}
impl CustomerGroup {
    pub fn json(&self) -> Value {
        json!({
            "id": self.id,
            "code": self.code,
            "name": self.name,
            "active": self.active,
            "revision": self.revision,
            "member_count": self.member_count,
        })
    }
}

#[derive(Clone, Debug)]
pub(crate) struct GroupMember {
    pub id: i64,
    pub customer_kind: String,
    pub customer_id: i64,
    pub customer_code: String,
}

pub(crate) async fn list_customer_groups(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    include_inactive: bool,
) -> bilibi_database::Result<Vec<CustomerGroup>> {
    let rows = c
        .query(
            "SELECT g.id, g.code, g.name, g.active, g.revision, COUNT(m.id) AS member_count \
             FROM commerce_sales_customer_groups g \
             LEFT JOIN commerce_sales_customer_group_members m \
               ON m.tenant_id=g.tenant_id AND m.company_id=g.company_id AND m.group_id=g.id \
             WHERE g.tenant_id=$1 AND g.company_id=$2 AND ($3 OR g.active) \
             GROUP BY g.id \
             ORDER BY g.code, g.id",
            &[&tenant, &company, &include_inactive],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| CustomerGroup {
            id: r.get(0),
            code: r.get(1),
            name: r.get(2),
            active: r.get(3),
            revision: r.get(4),
            member_count: r.get(5),
        })
        .collect())
}

pub(crate) async fn get_customer_group(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    id: i64,
) -> bilibi_database::Result<Option<CustomerGroup>> {
    let row = c
        .query_opt(
            "SELECT g.id, g.code, g.name, g.active, g.revision, COUNT(m.id) AS member_count \
             FROM commerce_sales_customer_groups g \
             LEFT JOIN commerce_sales_customer_group_members m \
               ON m.tenant_id=g.tenant_id AND m.company_id=g.company_id AND m.group_id=g.id \
             WHERE g.tenant_id=$1 AND g.company_id=$2 AND g.id=$3 \
             GROUP BY g.id",
            &[&tenant, &company, &id],
        )
        .await?;
    Ok(row.map(|r| CustomerGroup {
        id: r.get(0),
        code: r.get(1),
        name: r.get(2),
        active: r.get(3),
        revision: r.get(4),
        member_count: r.get(5),
    }))
}

pub(crate) async fn list_group_members(
    c: &dyn OperationClient,
    tenant: i64,
    company: i64,
    group_id: i64,
) -> bilibi_database::Result<Vec<GroupMember>> {
    let rows = c
        .query(
            "SELECT id, customer_kind, customer_id, customer_code \
             FROM commerce_sales_customer_group_members \
             WHERE tenant_id=$1 AND company_id=$2 AND group_id=$3 \
             ORDER BY customer_code, id",
            &[&tenant, &company, &group_id],
        )
        .await?;
    Ok(rows
        .into_iter()
        .map(|r| GroupMember {
            id: r.get(0),
            customer_kind: r.get(1),
            customer_id: r.get(2),
            customer_code: r.get(3),
        })
        .collect())
}

#[derive(Clone, Debug)]
pub(crate) struct VerifiedCustomer {
    pub kind: String,
    pub id: i64,
    pub code: String,
    pub name: String,
}

pub(crate) async fn verify_customer(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    records: &Records,
    parties: &PartyProofs,
    customer_kind: &str,
    customer_code: &str,
) -> Result<VerifiedCustomer> {
    if !["company", "person"].contains(&customer_kind) {
        return Err(bilibi_agent_api::invalid(
            "customer_kind",
            "Choose Company or Person.",
        ));
    }
    let identity = parties
        .parties_by_codes(c, scope, &[customer_code.to_owned()])
        .await?
        .into_iter()
        .find(|i| i.record_kind() == customer_kind)
        .ok_or_else(|| {
            bilibi_agent_api::invalid(
                "customer_code",
                "That Core company or person is not available.",
            )
        })?;
    records
        .check(c, scope, customer_kind, &identity.record_id().to_string())
        .await?
        .map_err(|_| {
            bilibi_agent_api::invalid(
                "customer_code",
                "You cannot use that Core company or person.",
            )
        })?;
    if identity.status != "active"
        || (customer_kind == "company" && identity.record_id() == company)
    {
        return Err(bilibi_agent_api::invalid(
            "customer_code",
            "Choose an active customer other than the current company.",
        ));
    }
    Ok(VerifiedCustomer {
        kind: customer_kind.to_owned(),
        id: identity.record_id(),
        code: identity.code,
        name: identity.name,
    })
}

pub(crate) async fn affiliated_person_ids(
    c: &dyn OperationClient,
    tenant: i64,
    organisation_id: i64,
    person_ids: &[i64],
) -> bilibi_database::Result<Vec<i64>> {
    if person_ids.is_empty() {
        return Ok(Vec::new());
    }
    let rows = c
        .query(
            "SELECT DISTINCT person_id FROM person_affiliations \
             WHERE tenant_id=$1 AND organisation_id=$2 AND person_id = ANY($3) \
               AND unlinked_at IS NULL \
               AND (effective_from IS NULL OR effective_from <= (SELECT base_company_today($1,NULL))) \
               AND (effective_to IS NULL OR effective_to >= (SELECT base_company_today($1,NULL)))",
            &[&tenant, &organisation_id, &person_ids],
        )
        .await?;
    Ok(rows.into_iter().map(|r| r.get(0)).collect())
}

pub(crate) async fn verify_contact(
    c: &dyn OperationClient,
    scope: &Scope,
    records: &Records,
    parties: &PartyProofs,
    customer_kind: &str,
    customer_id: i64,
    contact_id: i64,
) -> Result<(i64, String, String)> {
    let person_id = PersonId::new(contact_id)
        .map_err(|_| bilibi_agent_api::invalid("contact_id", "Choose a valid contact person."))?;
    records
        .check(c, scope, "person", &contact_id.to_string())
        .await?
        .map_err(|_| {
            bilibi_agent_api::invalid("contact_id", "That contact person is not available.")
        })?;
    let identity = match parties
        .party_identity(c, scope, PartyId::Person(person_id))
        .await
    {
        Ok(identity) => identity,
        Err(bilibi_database::Error::NotFound) => {
            return Err(bilibi_agent_api::invalid(
                "contact_id",
                "That contact person is not available.",
            ));
        }
        Err(error) => return Err(error.into()),
    };
    if identity.status != "active" {
        return Err(bilibi_agent_api::invalid(
            "contact_id",
            "Choose an active contact person.",
        ));
    }
    if customer_kind == "company" {
        let affiliated = c
            .query_opt(
                "SELECT 1 FROM person_affiliations \
                 WHERE tenant_id=$1 AND person_id=$2 AND organisation_id=$3 \
                   AND unlinked_at IS NULL \
                   AND (effective_from IS NULL OR effective_from <= (SELECT base_company_today($1,NULL))) \
                   AND (effective_to IS NULL OR effective_to >= (SELECT base_company_today($1,NULL))) \
                 LIMIT 1",
                &[&scope.tenant(), &identity.record_id(), &customer_id],
            )
            .await?;
        if affiliated.is_none() {
            return Err(bilibi_agent_api::invalid(
                "contact_id",
                "Choose a contact person affiliated with the customer company.",
            ));
        }
    }
    Ok((identity.record_id(), identity.code, identity.name))
}

pub(crate) async fn apply_contact(
    c: &dyn OperationClient,
    scope: &Scope,
    v: &Value,
    facts: &mut Value,
    records: &Records,
    parties: &PartyProofs,
    recheck_existing: bool,
) -> Result<()> {
    let customer_kind = text(facts, "customer_kind").to_owned();
    let customer_id = facts["customer_id"].as_i64().unwrap_or(0);
    match v.get("contact_id") {
        None => {
            if recheck_existing && customer_kind == "company" {
                if let Some(existing_id) = facts["contact_id"].as_i64().filter(|id| *id > 0) {
                    let (contact_id, contact_code, contact_name) = verify_contact(
                        c,
                        scope,
                        records,
                        parties,
                        &customer_kind,
                        customer_id,
                        existing_id,
                    )
                    .await?;
                    facts["contact_id"] = json!(contact_id);
                    facts["contact_code"] = json!(contact_code);
                    facts["contact_name"] = json!(contact_name);
                }
            }
        }
        Some(Value::Null) => {
            facts["contact_id"] = Value::Null;
            facts["contact_code"] = Value::Null;
            facts["contact_name"] = Value::Null;
        }
        Some(_) => {
            let id = integer(v, "contact_id")?;
            let (contact_id, contact_code, contact_name) =
                verify_contact(c, scope, records, parties, &customer_kind, customer_id, id).await?;
            facts["contact_id"] = json!(contact_id);
            facts["contact_code"] = json!(contact_code);
            facts["contact_name"] = json!(contact_name);
        }
    }
    Ok(())
}

pub(crate) async fn preview_create_group(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    v: &Value,
) -> Result<(String, String)> {
    let code = normalize_code(text(v, "code"), "code", 50)?;
    let name = required(v, "name", 160)?;
    if c.query_opt(
        "SELECT id FROM commerce_sales_customer_groups WHERE tenant_id=$1 AND company_id=$2 AND code=$3",
        &[&scope.tenant(), &company, &code],
    )
    .await?
    .is_some()
    {
        return Err(bilibi_agent_api::invalid(
            "code",
            "This customer group code already exists.",
        ));
    }
    Ok((code, name))
}

pub(crate) async fn commit_create_group(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    v: &Value,
) -> Result<CustomerGroup> {
    let (code, name) = preview_create_group(tx.sql(), scope, company, v).await?;
    let tenant = scope.tenant();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    "INSERT INTO commerce_sales_customer_groups (tenant_id, company_id, code, name) \
                     VALUES ($1, $2, $3, $4) RETURNING id, code, name, active, revision",
                    &[&tenant, &company, &code, &name],
                )
                .await?;
            let saved = CustomerGroup {
                id: row.get(0),
                code: row.get(1),
                name: row.get(2),
                active: row.get(3),
                revision: row.get(4),
                member_count: 0,
            };
            let change = Change {
                kind: "commerce.sales.customer_group".into(),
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

pub(crate) async fn preview_update_group(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    v: &Value,
) -> Result<(CustomerGroup, String, bool)> {
    let id = integer(v, "id")?;
    let revision = integer(v, "revision")?;
    let old = get_customer_group(c, scope.tenant(), company, id)
        .await?
        .ok_or(Error::NotFound)?;
    if revision != old.revision {
        return Err(bilibi_agent_api::record_changed(old.revision));
    }
    let name = if v.get("name").is_some() {
        required(v, "name", 160)?
    } else {
        old.name.clone()
    };
    let active = v
        .get("active")
        .and_then(Value::as_bool)
        .unwrap_or(old.active);
    Ok((old, name, active))
}

pub(crate) async fn commit_update_group(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    v: &Value,
) -> Result<CustomerGroup> {
    let (old, name, active) = preview_update_group(tx.sql(), scope, company, v).await?;
    let tenant = scope.tenant();
    let id = old.id;
    let member_count = old.member_count;
    let before = old.json();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    "UPDATE commerce_sales_customer_groups SET name=$4, active=$5, revision=revision+1 \
                     WHERE tenant_id=$1 AND company_id=$2 AND id=$3 \
                     RETURNING id, code, name, active, revision",
                    &[&tenant, &company, &id, &name, &active],
                )
                .await?;
            let saved = CustomerGroup {
                id: row.get(0),
                code: row.get(1),
                name: row.get(2),
                active: row.get(3),
                revision: row.get(4),
                member_count,
            };
            let change = Change {
                kind: "commerce.sales.customer_group".into(),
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

pub(crate) async fn preview_assign_member(
    c: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    v: &Value,
    records: &Records,
    parties: &PartyProofs,
) -> Result<(CustomerGroup, String, i64, String)> {
    let group_id = integer(v, "group_id")?;
    let group = get_customer_group(c, scope.tenant(), company, group_id)
        .await?
        .ok_or(Error::NotFound)?;
    if !group.active {
        return Err(bilibi_agent_api::invalid(
            "group_id",
            "Activate this customer group before adding customers.",
        ));
    }
    let kind = required(v, "customer_kind", 20)?;
    let code = required(v, "customer_code", 255)?;
    let customer = verify_customer(c, scope, company, records, parties, &kind, &code).await?;
    Ok((group, customer.kind, customer.id, customer.code))
}

pub(crate) async fn commit_assign_member(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    v: &Value,
    records: &Records,
    parties: &PartyProofs,
) -> Result<Value> {
    let (group, customer_kind, customer_id, customer_code) =
        preview_assign_member(tx.sql(), scope, company, v, records, parties).await?;
    let tenant = scope.tenant();
    let group_id = group.id;
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_one(
                    "INSERT INTO commerce_sales_customer_group_members \
                     (tenant_id, company_id, group_id, customer_kind, customer_id, customer_code) \
                     VALUES ($1, $2, $3, $4, $5, $6) \
                     ON CONFLICT (tenant_id, company_id, group_id, customer_kind, customer_id) \
                     DO UPDATE SET customer_code = EXCLUDED.customer_code \
                     RETURNING id",
                    &[
                        &tenant,
                        &company,
                        &group_id,
                        &customer_kind,
                        &customer_id,
                        &customer_code,
                    ],
                )
                .await?;
            let id: i64 = row.get(0);
            let out = json!({
                "id": id,
                "group_id": group_id,
                "customer_kind": customer_kind,
                "customer_id": customer_id,
                "customer_code": customer_code,
            });
            let change = Change {
                kind: "commerce.sales.customer_group_member".into(),
                id,
                old: json!({}),
                new: out.clone(),
            };
            Ok((out, vec![change]))
        })
    })
    .await
    .map_err(Into::into)
}

pub(crate) async fn commit_remove_member(
    tx: &mut MutationTransaction<'_>,
    scope: &Scope,
    company: i64,
    v: &Value,
) -> Result<Value> {
    let group_id = integer(v, "group_id")?;
    let customer_kind = required(v, "customer_kind", 20)?;
    let customer_id = integer(v, "customer_id")?;
    let tenant = scope.tenant();
    tx.mutate(move |sql| {
        Box::pin(async move {
            let row = sql
                .query_opt(
                    "DELETE FROM commerce_sales_customer_group_members \
                     WHERE tenant_id=$1 AND company_id=$2 AND group_id=$3 AND customer_kind=$4 AND customer_id=$5 \
                     RETURNING id, customer_code",
                    &[&tenant, &company, &group_id, &customer_kind, &customer_id],
                )
                .await?
                .ok_or(bilibi_database::Error::NotFound)?;
            let id: i64 = row.get(0);
            let code: String = row.get(1);
            let old = json!({
                "id": id,
                "group_id": group_id,
                "customer_kind": customer_kind,
                "customer_id": customer_id,
                "customer_code": code,
            });
            let change = Change {
                kind: "commerce.sales.customer_group_member".into(),
                id,
                old,
                new: json!({}),
            };
            Ok((json!({"removed": true, "id": id}), vec![change]))
        })
    })
    .await
    .map_err(Into::into)
}
