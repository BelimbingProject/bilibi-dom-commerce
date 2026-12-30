//! What the History of each sales page shows, and who may see it. The Platform
//! puts the control on the page's title row and asks these declarations again on
//! every read (`apps/base/authz/README.md`, History of a page). Each owner
//! decides "may edit" as the page's writes decide it: the permission, in the
//! record's company, at a company this person works at.
use crate::{
    catalog, companies, contributions::PAGES, operations::services, records, COUNTER_REVERSE,
    MANAGE, RETURNS_MANAGE, VIEW,
};
use bilibi_authz::history::{HistoryOwner, Reader, Shows, Trail, TrailSet};
use bilibi_database::{Db, Error, Result};
use bilibi_tenancy::{ProofFuture, Scope};
use std::collections::{hash_map::Entry, BTreeMap, HashMap};
use tokio_postgres::GenericClient;

bilibi_authz::page_history!(
    "commerce/sales",
    PAGES,
    ["quotations", "orders", "deliveries", "returns"],
    Shows::None("New records and rows open pages with their own History.")
);
bilibi_authz::page_history!(
    "commerce/sales",
    PAGES,
    ["quotation"],
    Shows::Owner {
        owner: &Document::Quotation,
        query: &[]
    }
);
bilibi_authz::page_history!(
    "commerce/sales",
    PAGES,
    ["order"],
    Shows::Owner {
        owner: &Document::Order,
        query: &[]
    }
);
bilibi_authz::page_history!(
    "commerce/sales",
    PAGES,
    ["delivery"],
    Shows::Owner {
        owner: &Document::Delivery,
        query: &[]
    }
);
bilibi_authz::page_history!(
    "commerce/sales",
    PAGES,
    ["return"],
    Shows::Owner {
        owner: &Document::Return,
        query: &[]
    }
);
bilibi_authz::page_history!(
    "commerce/sales",
    PAGES,
    ["customer_prices"],
    Shows::Owner {
        owner: &Catalog::CustomerPrices,
        query: &["company"]
    }
);
bilibi_authz::page_history!(
    "commerce/sales",
    PAGES,
    ["incoterms"],
    Shows::Owner {
        owner: &Catalog::Incoterms,
        query: &["company"]
    }
);
bilibi_authz::page_history!(
    "commerce/sales",
    PAGES,
    ["payment_terms"],
    Shows::Owner {
        owner: &Catalog::PaymentTerms,
        query: &["company"]
    }
);

/// Bookkeeping and hand-off values no sales page shows.
const DOCUMENT_HIDDEN: &[&str] = &[
    "revision",
    "kind",
    "code",
    "number",
    "invoice_failure",
    "invoice_terms",
];
const CATALOG_HIDDEN: &[&str] = &[
    "revision",
    "member_count",
    "standard",
    "target_kind",
    "customer_kind",
    "customer_id",
];

/// Whether this person works at `company` with every one of `keys` there, and
/// may open its sales pages.
async fn works_with(
    client: &(impl GenericClient + Sync),
    scope: &Scope,
    company: i64,
    keys: &[&str],
) -> Result<bool> {
    for key in [VIEW].iter().chain(keys) {
        let held = companies::allowed(client, scope, key).await?;
        if !held.iter().any(|held| held.id == company) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// One sales document's own page.
#[derive(Clone, Copy)]
enum Document {
    Quotation,
    Order,
    Delivery,
    Return,
}

impl Document {
    /// The stored document kind, its audit kind and the permission its writes need.
    fn facts(self) -> (&'static str, &'static str, &'static str) {
        match self {
            Self::Quotation => ("quotation", records::QUOTATION_KIND, MANAGE),
            Self::Order => ("order", records::ORDER_KIND, MANAGE),
            Self::Delivery => ("delivery", records::DELIVERY_KIND, MANAGE),
            Self::Return => ("return", records::RETURN_KIND, RETURNS_MANAGE),
        }
    }
}

impl HistoryOwner for Document {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            let Some(id) = address.get("id").and_then(|id| id.parse::<i64>().ok()) else {
                return Ok(None);
            };
            let (kind, audit, key) = self.facts();
            let client = db.get().await?;
            let Some(row) = client
                .query_opt(
                    "SELECT company_id, COALESCE(external_source,'')<>'', \
                     COALESCE(facts->'counter_sale'='true'::jsonb, false) \
                     FROM commerce_sales_documents WHERE tenant_id=$1 AND id=$2 AND kind=$3",
                    &[&scope.tenant(), &id, &kind],
                )
                .await?
            else {
                return Ok(None);
            };
            let (company, external, counter): (i64, bool, bool) =
                (row.get(0), row.get(1), row.get(2));
            // A record another system is the master of has nothing to edit here.
            // A Sales supervisor edits a counter order by undoing its sale.
            let may_see = reader == Reader::Auditor
                || (!external
                    && (works_with(&**client, scope, company, &[key]).await?
                        || (counter
                            && works_with(
                                &**client,
                                scope,
                                company,
                                &[COUNTER_REVERSE, RETURNS_MANAGE],
                            )
                            .await?)));
            Ok(may_see.then(|| Trail::record(&[audit], id.to_string()).hiding(DOCUMENT_HIDDEN)))
        })
    }
}

/// A list a company edits in place.
enum Catalog {
    CustomerPrices,
    Incoterms,
    PaymentTerms,
}

impl HistoryOwner for Catalog {
    fn trail<'a>(
        &'a self,
        db: &'a Db,
        scope: &'a Scope,
        address: &'a BTreeMap<String, String>,
        reader: Reader,
    ) -> ProofFuture<'a, Option<Trail>> {
        Box::pin(async move {
            let client = db.get().await?;
            let allowed: Vec<i64> = companies::allowed(&**client, scope, VIEW)
                .await?
                .iter()
                .map(|company| company.id)
                .collect();
            // The company the page itself shows for this address.
            let picked = companies::page_company(
                address.contains_key("company"),
                address.get("company").map_or("", String::as_str),
                scope.current_company().map(|company| company.get()),
                &allowed,
            );
            let Some(company) = picked else {
                return Ok(None);
            };
            if reader == Reader::Editor && !works_with(&**client, scope, company, &[MANAGE]).await?
            {
                return Ok(None);
            }
            let tenant = scope.tenant();
            let sets = match self {
                Self::Incoterms => catalog::list_incoterms(&**client, tenant, company, true)
                    .await?
                    .into_iter()
                    .filter_map(|term| term.id)
                    .map(|id| {
                        TrailSet::new("commerce.sales.incoterm", "Incoterm", &["code"]).of(id)
                    })
                    .collect(),
                Self::PaymentTerms => catalog::list_payment_terms(&**client, tenant, company, true)
                    .await?
                    .into_iter()
                    .map(|term| {
                        TrailSet::new("commerce.sales.payment_term", "Payment term", &["code"])
                            .of(term.id)
                    })
                    .collect(),
                Self::CustomerPrices => customer_prices(&**client, scope, company).await?,
            };
            Ok(Trail::sets(sets).map(|trail| trail.hiding(CATALOG_HIDDEN)))
        })
    }
}

/// A company's customer groups, their members and its price tiers. A tier is
/// headed by its product and who it is for, as its row is.
async fn customer_prices(
    client: &(impl GenericClient + bilibi_agent_api::OperationClient + Sync),
    scope: &Scope,
    company: i64,
) -> Result<Vec<TrailSet>> {
    let tenant = scope.tenant();
    let mut sets = Vec::new();
    for group in catalog::list_customer_groups(client, tenant, company, true).await? {
        sets.push(
            TrailSet::new("commerce.sales.customer_group", "Customer group", &["code"])
                .of(group.id),
        );
        // By group, so a removed member stays in the list.
        sets.push(
            TrailSet::new(
                "commerce.sales.customer_group_member",
                format!("Group member · {}", group.code),
                &["customer_code"],
            )
            .holding("group_id", group.id),
        );
    }
    let products = &services().map_err(|_| Error::Internal)?.products;
    let mut names = HashMap::new();
    for tier in catalog::list_price_tiers(client, tenant, company, None, "", true).await? {
        let name = match names.entry(tier.product_id) {
            Entry::Occupied(known) => known.into_mut(),
            // No name for a product this person may not see.
            Entry::Vacant(unknown) => {
                unknown.insert(match products.get(client, scope, tier.product_id).await {
                    Ok(product) => Some(product.name),
                    Err(Error::Forbidden | Error::NotFound) => None,
                    Err(error) => return Err(error),
                })
            }
        };
        let title = std::iter::once("Price tier")
            .chain(name.as_deref())
            .chain(tier.group_code.as_deref().or(tier.customer_code.as_deref()))
            .collect::<Vec<_>>()
            .join(" · ");
        sets.push(TrailSet::new("commerce.sales.price_tier", title, &[]).of(tier.id));
    }
    Ok(sets)
}
