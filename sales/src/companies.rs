//! Which companies a sales page may read. A missing company is not company 0.
//! The set is `work_companies`: operating companies where this person holds
//! the key. The tenant and the role decide it. A trading partner is left out.
use bilibi_database::{Error, Result};
use bilibi_tenancy::Scope;
use tokio_postgres::GenericClient;

#[derive(Clone, Debug)]
pub(crate) struct Company {
    pub id: i64,
    pub name: String,
}

/// Operating companies where `scope` holds `key`, in name order. Ids are
/// always positive. An empty result means the page shows no rows. This is
/// the set `work_companies` returns for that key.
pub(crate) async fn allowed(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    key: &str,
) -> Result<Vec<Company>> {
    let mut visible: Vec<Company> = bilibi_company::work_companies(client, scope, &[key])
        .await?
        .into_iter()
        .filter_map(|company| {
            let id = company.id.get();
            (id > 0).then_some(Company {
                id,
                name: company.name,
            })
        })
        .collect();
    visible.sort_by(|a, b| a.name.cmp(&b.name).then(a.id.cmp(&b.id)));
    Ok(visible)
}

/// `company` is one of `allowed`. Company 0 is never a grant.
pub(crate) async fn holds(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    key: &str,
) -> Result<()> {
    if holds_key(client, scope, company, key).await? {
        Ok(())
    } else {
        Err(Error::NotFound)
    }
}

/// Whether `scope` holds `key` in `company`. Company 0 is never held.
/// Uses the grants read that does not require a current desk.
async fn holds_key(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    key: &str,
) -> Result<bool> {
    if company < 1 {
        return Ok(false);
    }
    let grants = bilibi_authz::effective_grants_in_company(client, scope, Some(company)).await?;
    Ok(grants.allowed.contains(key))
}

/// The company that owns document `id` of `kind`, when that company is allowed.
pub(crate) async fn document_company(
    client: &(impl GenericClient + Sync),
    tenant: i64,
    kind: &str,
    id: i64,
    allowed: &[i64],
) -> Result<Option<i64>> {
    if allowed.is_empty() || allowed.iter().any(|company| *company < 1) {
        return Ok(None);
    }
    let row = client
        .query_opt(
            "SELECT company_id FROM commerce_sales_documents WHERE tenant_id=$1 AND id=$2 AND kind=$3 AND company_id = ANY($4) AND company_id > 0",
            &[&tenant, &id, &kind, &allowed],
        )
        .await?;
    Ok(row.and_then(|row| {
        let company: i64 = row.get(0);
        (company > 0).then_some(company)
    }))
}

/// Which company the list is narrowed to.
///
/// A missing query key pre-selects the current desk when that company is
/// allowed. An explicit empty value means every allowed company, even when a
/// desk is current. The result is never 0.
pub(crate) fn pick_company(
    query_has_company: bool,
    raw: &str,
    current: Option<i64>,
    allowed: &[i64],
) -> Option<i64> {
    let allowed_id = |id: i64| id > 0 && allowed.contains(&id);
    if query_has_company {
        raw.parse().ok().filter(|id| allowed_id(*id))
    } else {
        current.filter(|id| allowed_id(*id))
    }
}

#[cfg(test)]
mod tests {
    use super::pick_company;

    #[test]
    fn no_desk_and_no_param_lists_every_allowed_company() {
        assert_eq!(pick_company(false, "", None, &[3, 4]), None);
    }

    #[test]
    fn a_desk_is_preselected_when_the_query_has_no_company() {
        assert_eq!(pick_company(false, "", Some(4), &[3, 4]), Some(4));
    }

    #[test]
    fn an_explicit_empty_company_lists_every_company_even_with_a_desk() {
        assert_eq!(pick_company(true, "", Some(4), &[3, 4]), None);
    }

    #[test]
    fn company_zero_and_unknown_ids_are_not_a_filter() {
        assert_eq!(pick_company(true, "0", Some(4), &[3, 4]), None);
        assert_eq!(pick_company(true, "9", None, &[3, 4]), None);
        assert_eq!(pick_company(false, "", Some(0), &[3, 4]), None);
    }

    #[test]
    fn an_allowed_company_param_is_kept() {
        assert_eq!(pick_company(true, "3", Some(4), &[3, 4]), Some(3));
    }
}
