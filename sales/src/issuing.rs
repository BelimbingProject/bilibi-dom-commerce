//! `company_id` on a sales call is the company that issues the document.
//!
//! Core Company already refuses a customer, vendor or prospect. That refusal
//! looks like a missing capability. When the caller can already read the
//! company, and can already sell from some issuing company, say what to send
//! instead. A company the caller cannot read keeps the original refusal, so
//! the answer does not reveal that the company exists.
use bilibi_agent_api::OperationClient;
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;

/// The same trade roles Core Company treats as not an issuing company.
const TRADING: &[&str] = &["customer", "vendor", "prospect"];

/// Companies the tenant trades as: each sits in the primary company's
/// hierarchy, or no current customer, vendor or prospect relationship points
/// at it. A company in that hierarchy stays issuing even when a trade
/// relationship also points at it.
const ISSUING_IDS_SQL: &str = "\
WITH RECURSIVE primary_company AS (\
 SELECT company_id AS id FROM tenant_primary_companies WHERE tenant_id=$1), \
 up(id,parent_id) AS (\
  SELECT c.id,c.parent_id FROM companies c JOIN primary_company p ON p.id=c.id \
  WHERE c.tenant_id=$1 AND c.deleted_at IS NULL \
  UNION SELECT c.id,c.parent_id FROM companies c JOIN up ON c.id=up.parent_id \
  WHERE c.tenant_id=$1 AND c.deleted_at IS NULL), \
 down(id) AS (\
  SELECT c.id FROM companies c JOIN primary_company p ON p.id=c.id \
  WHERE c.tenant_id=$1 AND c.deleted_at IS NULL \
  UNION SELECT c.id FROM companies c JOIN down ON c.parent_id=down.id \
  WHERE c.tenant_id=$1 AND c.deleted_at IS NULL) \
SELECT c.id FROM companies c \
WHERE c.tenant_id=$1 AND c.deleted_at IS NULL AND (\
 EXISTS(SELECT 1 FROM up WHERE id=c.id UNION SELECT 1 FROM down WHERE id=c.id) \
 OR NOT EXISTS(\
  SELECT 1 FROM company_relationships r \
  JOIN company_relationship_roles role ON role.tenant_id=r.tenant_id AND role.id=r.role_id \
  WHERE r.tenant_id=$1 AND r.target_organisation_id=c.id AND r.unlinked_at IS NULL \
  AND (r.effective_from IS NULL OR r.effective_from<=base_company_today(r.tenant_id,r.source_organisation_id)) \
  AND (r.effective_to IS NULL OR r.effective_to>=base_company_today(r.tenant_id,r.source_organisation_id)) \
  AND role.code = ANY($2::text[])))";

pub(crate) const NOT_ISSUING: &str =
    "company_id must be an issuing company you can use for sales, not a customer company.";

/// Replace a capability refusal with [`NOT_ISSUING`] only when that sentence
/// tells the caller something they can already see.
pub(crate) async fn explain(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
    key: &str,
    error: Error,
) -> bilibi_agent_api::Result<()> {
    if !matches!(error, Error::Forbidden) {
        return Err(error.into());
    }
    let issuing_ids = issuing_company_ids(client, scope).await?;
    if !holds_sales_key(client, scope, &issuing_ids, key).await? {
        return Err(error.into());
    }
    if !can_read_company(client, scope, company).await? {
        return Err(error.into());
    }
    if issuing_ids.contains(&company) {
        return Err(error.into());
    }
    Err(bilibi_agent_api::invalid("company_id", NOT_ISSUING))
}

/// Companies this tenant can issue a sales document from.
async fn issuing_company_ids(client: &dyn OperationClient, scope: &Scope) -> Result<Vec<i64>> {
    let rows = client
        .query(ISSUING_IDS_SQL, &[&scope.tenant(), &TRADING])
        .await?;
    Ok(rows.iter().map(|row| row.get(0)).collect())
}

/// Whether `scope` holds `key` in at least one issuing company.
///
/// The company crate does not offer this read on every platform revision this
/// domain mounts. The company list is [`ISSUING_IDS_SQL`]; the grant read is
/// [`bilibi_authz::holds_any_in_companies`].
async fn holds_sales_key(
    client: &dyn OperationClient,
    scope: &Scope,
    companies: &[i64],
    key: &str,
) -> Result<bool> {
    if companies.is_empty() {
        return Ok(false);
    }
    let sql = client.sql_client().await?;
    bilibi_authz::holds_any_in_companies(sql, scope, companies, &[key]).await
}

async fn can_read_company(
    client: &dyn OperationClient,
    scope: &Scope,
    company: i64,
) -> Result<bool> {
    let Ok(services) = crate::operations::services() else {
        return Ok(false);
    };
    Ok(services
        .records
        .check(client, scope, "company", &company.to_string())
        .await?
        .is_ok())
}
